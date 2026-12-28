"""Exercise the real DLL and UI on an isolated Win32 desktop without audio or registration."""

import ctypes as c
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import uuid
import winreg
from ctypes import wintypes
from pathlib import Path

from asio_layout import Asio, Control, Factory, WinMsg

# Window styles and messages used to check double-click maximize and tray behavior.
GWL_STYLE = -16
WS_MINIMIZEBOX = 0x20000
WM_NCLBUTTONDBLCLK = 0xA3
HTCAPTION = 2
VK_F4 = 115
VK_ESCAPE = 27
# SYNCHRONIZE is sufficient to wait on the process or its GUI thread.
SYNCHRONIZE = 0x100000
DESKTOP_ALL_SPECIFIC_RIGHTS = 0x1FF

user32 = c.WinDLL("user32", use_last_error=True)
kernel32 = c.WinDLL("kernel32", use_last_error=True)
Pointer = c.c_void_p
Int32 = c.c_int32

LANGUAGE_FILE = Path("AsioLinkRust") / "Language.txt"
LANGUAGE_CODES = (b"ru", b"en")
SAVED_LANGUAGE = {"embedded": 1, "external": 0}


def installer_language():
    # Read the x64 installer default without modifying the machine registry.
    try:
        with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, r"Software\ASIO Link Pro X") as key:
            code, kind = winreg.QueryValueEx(key, "Language")
    except FileNotFoundError:
        return 0  # Portable build without an installer.
    if kind != winreg.REG_SZ:
        return 0
    return 0 if code.strip().lower() == "ru" else 1


def control_text(window, item):
    buffer = c.create_unicode_buffer(128)
    user32.GetDlgItemTextW(window, item, buffer, len(buffer))
    return buffer.value


def check_language(menu, language):
    assert (
        user32.SendDlgItemMessageW(menu, Control.LANGUAGE, WinMsg.COMBO_SELECTION, 0, 0) == language
    )
    assert control_text(menu, Control.LANGUAGE_LABEL) == ("Язык", "Language")[language]


def check_picker_language(dialog_window, language):
    assert (
        control_text(dialog_window, Control.PICKER_PROMPT)
        == ("Выберите ASIO-драйвер.", "Select an ASIO driver.")[language]
    )
    assert (
        control_text(dialog_window, Control.WDM)
        == ("Включить ASIOVADPRO", "Enable ASIOVADPRO")[language]
    )
    assert control_text(dialog_window, 1) == ("ОК", "OK")[language]
    assert control_text(dialog_window, 2) == ("Отмена", "Cancel")[language]
    count = user32.SendDlgItemMessageW(dialog_window, Control.DRIVER, WinMsg.COMBO_COUNT, 0, 0)
    prompt = c.create_unicode_buffer(128)
    assert (
        0
        < user32.SendDlgItemMessageW(dialog_window, Control.DRIVER, WinMsg.COMBO_TEXT_LENGTH, 0, 0)
        < len(prompt)
    )
    user32.SendDlgItemMessageW(dialog_window, Control.DRIVER, WinMsg.COMBO_TEXT, 0, prompt)
    labels = (
        ("ASIO-драйверы x64 не найдены", "No x64 ASIO drivers found"),
        ("Выберите ASIO x64", "Select ASIO x64"),
    )
    assert prompt.value == labels[count > 1][language]


def switch_open_picker(dialog_window, initial_language, selection):
    # Deliver the settings notification to this dialog alone. Its DAW thread
    # must work even when the mixer has not processed the broadcast yet.
    message = user32.RegisterWindowMessageW("ASIO.Link.Pro.X.SettingsChanged.1")
    assert message
    count = user32.SendDlgItemMessageW(dialog_window, Control.DRIVER, WinMsg.COMBO_COUNT, 0, 0)
    for language in (1 - initial_language, initial_language):
        LANGUAGE_FILE.write_bytes(LANGUAGE_CODES[language])
        user32.SendMessageW(dialog_window, message, 0, 0)
        check_picker_language(dialog_window, language)
        assert (
            user32.SendDlgItemMessageW(dialog_window, Control.DRIVER, WinMsg.COMBO_COUNT, 0, 0)
            == count
        )
        assert (
            user32.SendDlgItemMessageW(dialog_window, Control.DRIVER, WinMsg.COMBO_SELECTION, 0, 0)
            == selection
        )
        assert (
            user32.SendDlgItemMessageW(dialog_window, Control.WDM, WinMsg.BUTTON_STATE, 0, 0) == 0
        )
        assert bool(user32.IsWindowEnabled(Pointer(user32.GetDlgItem(dialog_window, 1)))) == bool(
            selection
        )


def shared_settings(daw_pid, language):
    # This desktop and LOCALAPPDATA are private to the test.
    user32.FindWindowExW.restype = Pointer
    user32.GetDlgItem.restype = Pointer

    def wait_for(check):
        deadline = time.monotonic() + 6
        while time.monotonic() < deadline:
            result = check()
            if result:
                return result
            time.sleep(0.025)
        raise AssertionError("settings did not synchronize")

    def dialog(pid):
        window = Pointer()
        while True:
            window = Pointer(user32.FindWindowExW(None, window, "#32770", "ASIO Link Pro X"))
            if not window:
                return None
            owner = wintypes.DWORD()
            user32.GetWindowThreadProcessId(window, c.byref(owner))
            if (
                owner.value == pid
                and user32.IsWindowVisible(window)
                and user32.GetDlgItem(window, Control.STRICT_CLOCK)
            ):
                return window

    def checked(window, item):
        return user32.SendDlgItemMessageW(window, item, WinMsg.BUTTON_STATE, 0, 0) == 1

    def click(window, item):
        user32.SendDlgItemMessageW(window, item, WinMsg.CLICK, 0, 0)

    def wait_modal(title, items):
        # FindWindowW can see the dialog before Windows creates its children.
        def ready():
            window = Pointer(user32.FindWindowW("#32770", title))
            if (
                window
                and user32.IsWindowVisible(window)
                and all(user32.GetDlgItem(window, item) for item in items)
            ):
                return window

        return wait_for(ready)

    def about(settings, language):
        before = checked(settings, Control.EMBEDDED)
        assert user32.PostMessageW(
            Pointer(user32.GetDlgItem(settings, Control.ENGINE_INFO)), WinMsg.CLICK, 0, 0
        )
        title = ("Режимы движка", "Engine modes")[language]
        info = wait_modal(title, (100, 1))
        body = c.create_unicode_buffer(512)
        user32.GetDlgItemTextW(info, 100, body, len(body))
        assert ("Отдельный процесс", "Separate process")[language] in body.value
        assert body.value.count("+") == body.value.count("−") == 2
        click(info, 1)
        wait_for(lambda: not user32.IsWindow(info) and user32.IsWindowEnabled(settings))
        assert checked(settings, Control.EMBEDDED) == before
        assert user32.PostMessageW(
            Pointer(user32.GetDlgItem(settings, Control.ABOUT)), WinMsg.CLICK, 0, 0
        )
        title = ("О программе", "About")[language]
        window = wait_modal(title, (301, 302, 303, 304, 1))
        label = c.create_unicode_buffer(32)
        user32.GetDlgItemTextW(window, 304, label, len(label))
        assert label.value == ("Поддержать", "Donate")[language]
        click(window, 1)
        wait_for(lambda: not user32.IsWindow(window) and user32.IsWindowEnabled(settings))

    daw = wait_for(lambda: dialog(daw_pid))
    check_language(daw, language)
    online = os.environ.get("ASIO_TEST_GITHUB") == "1"
    assert checked(daw, Control.CHECK_UPDATES) == online
    if online:

        def status(window, item=Control.VERSION):
            buffer = c.create_unicode_buffer(128)
            user32.GetDlgItemTextW(window, item, buffer, 128)
            return buffer.value

        def released(window):
            return (
                "Обновлений нет" in status(window)
                or "Up to date" in status(window)
                or "GitHub" in status(window, Control.UPDATE)
            )

        wait_for(lambda: released(daw))
        click(daw, Control.CHECK_UPDATES)
    command = [str(Path.cwd() / "ASIO Link Pro X.exe")]
    proc = subprocess.Popen(command)
    try:
        main = Pointer(wait_for(lambda: user32.FindWindowW("AsioRustDesktopX64", None)))
        other = wait_for(lambda: dialog(proc.pid))
        check_language(other, language)
        embedded = daw_pid == os.getpid()
        assert checked(daw, Control.EMBEDDED) == checked(other, Control.EMBEDDED) == embedded
        click(other, Control.EMBEDDED)
        wait_for(lambda: checked(daw, Control.EMBEDDED) != embedded)
        click(daw, Control.EMBEDDED)
        wait_for(lambda: checked(other, Control.EMBEDDED) == embedded)
        assert (Path.cwd() / "AsioLinkRust" / "Engine.txt").read_bytes() == (
            b"1" if embedded else b"0"
        )
        assert not checked(other, Control.CHECK_UPDATES)
        if online:
            assert " · " not in status(other) and "GitHub" not in status(other, Control.UPDATE)
            click(other, Control.UPDATE)
            wait_for(lambda: released(other))
            assert not checked(other, Control.CHECK_UPDATES)
        click(other, Control.CHECK_UPDATES)
        wait_for(lambda: checked(daw, Control.CHECK_UPDATES))
        saved_check = Path.cwd() / "AsioLinkRust" / "Updates.txt"
        assert saved_check.read_bytes() == b"1"
        click(daw, Control.CHECK_UPDATES)
        wait_for(lambda: not checked(other, Control.CHECK_UPDATES))
        assert saved_check.read_bytes() == b"0"
        # Language updates must not discard unsaved controls either.
        click(other, Control.LOOPER)
        about(other, language)
        user32.SendDlgItemMessageW(daw, Control.LANGUAGE, WinMsg.COMBO_SELECT, 1 - language, 0)
        user32.SendMessageW(daw, WinMsg.COMMAND, Control.LANGUAGE | WinMsg.SELECTION_CHANGED, 0)
        wait_for(
            lambda: (
                user32.SendDlgItemMessageW(other, Control.LANGUAGE, WinMsg.COMBO_SELECTION, 0, 0)
                == 1 - language
            )
        )
        assert LANGUAGE_FILE.read_bytes() == LANGUAGE_CODES[1 - language]
        check_language(other, 1 - language)
        about(daw, 1 - language)
        assert checked(other, Control.LOOPER)
        # A local edit must survive an incoming update.
        assert checked(daw, Control.NETWORK) and checked(other, Control.NETWORK)
        click(daw, Control.NETWORK)
        click(daw, Control.STRICT_CLOCK)
        click(daw, 1)
        wait_for(
            lambda: checked(other, Control.STRICT_CLOCK) and not checked(other, Control.NETWORK)
        )
        assert checked(other, Control.LOOPER)
        user32.PostMessageW(
            Pointer(user32.FindWindowW("AsioLinkProX-" + str(os.getpid()), None)),
            WinMsg.KEYDOWN,
            VK_F4,
            0,
        )
        restored = wait_for(lambda: dialog(daw_pid))
        assert not checked(restored, Control.LOOPER)
        click(other, 1)
        wait_for(lambda: not dialog(proc.pid))
        wait_for(lambda: checked(restored, Control.LOOPER))
        assert checked(restored, Control.LOOPER) and checked(restored, Control.STRICT_CLOCK)
        saved = (Path.cwd() / "AsioLinkRust" / "Tool.bin").read_bytes()
        # Tool.bin stores LOOPER, NETWORK (inverted) and strict clock in adjacent bytes.
        assert saved[23] == saved[25] == 1
        assert not checked(restored, Control.NETWORK) and saved[24] == 2
        # A DAW owns its session. Its menu button must only dismiss the dialog.
        assert control_text(restored, Control.EXIT) == ("Закрыть меню", "Close menu")[1 - language]
        click(restored, Control.EXIT)
        wait_for(lambda: not dialog(daw_pid))
        assert user32.FindWindowW("AsioLinkProX-" + str(os.getpid()), None)
        assert not user32.GetWindowLongW(main, GWL_STYLE) & WS_MINIMIZEBOX
        for zoom in (True, False):
            assert user32.PostMessageW(main, WM_NCLBUTTONDBLCLK, HTCAPTION, 0)
            wait_for(lambda zoom=zoom: bool(user32.IsZoomed(main)) == zoom)
        # Escape closes the menu. Only the explicit exit button quits.
        assert user32.PostMessageW(main, WinMsg.KEYDOWN, VK_F4, 0)
        menu = wait_for(lambda: dialog(proc.pid))
        assert control_text(menu, Control.EXIT) == ("Выход", "Exit")[1 - language]
        assert user32.PostMessageW(
            Pointer(user32.GetDlgItem(menu, Control.EXIT)), WinMsg.KEYDOWN, VK_ESCAPE, 0
        )
        wait_for(lambda: not dialog(proc.pid))
        assert proc.poll() is None
        assert user32.PostMessageW(main, WinMsg.KEYDOWN, VK_F4, 0)
        click(wait_for(lambda: dialog(proc.pid)), 59)
        assert proc.wait(timeout=5) == 0
        # A fresh process must load the saved language without a change notification.
        proc = subprocess.Popen(command)
        main = Pointer(wait_for(lambda: user32.FindWindowW("AsioRustDesktopX64", None)))
        assert user32.PostMessageW(main, WinMsg.KEYDOWN, VK_F4, 0)
        menu = wait_for(lambda: dialog(proc.pid))
        check_language(menu, 1 - language)
        click(menu, Control.EXIT)
        assert proc.wait(timeout=5) == 0
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait()


def worker():
    if os.environ.get("ASIO_TEST_RESUME_EXE"):
        result = subprocess.run(
            [
                os.environ["ASIO_TEST_RESUME_EXE"],
                "--exact",
                "tests::recovery::resume_after_cancel",
                "--nocapture",
            ],
            cwd=Path(__file__).resolve().parents[1],
            capture_output=True,
            timeout=25,
            check=False,
        )
        assert not result.returncode and b"1 passed" in result.stdout, (
            result.stdout,
            result.stderr,
        )
        return

    def guid(text):
        return (c.c_uint8 * 16).from_buffer_copy(uuid.UUID(text).bytes_le)

    def call(obj, method_index, *args, ret=Int32):
        vtable = c.cast(obj, c.POINTER(c.POINTER(Pointer)))[0]
        invoke = c.WINFUNCTYPE(ret, Pointer, *args)(vtable[method_index])
        return lambda *values: invoke(obj, *values)

    dll = c.WinDLL(str(Path.cwd() / "asio_link_driver.dll"))
    driver_clsid = guid("7a8e54f6-fd54-4464-91e0-e84b6b5fb0ac")
    factory_iid = guid("00000001-0000-0000-c000-000000000046")
    factory = Pointer()
    assert dll.DllGetClassObject(driver_clsid, factory_iid, c.byref(factory)) == 0
    device = Pointer()
    assert (
        call(factory, Factory.CREATE_INSTANCE, Pointer, Pointer, Pointer)(
            None, driver_clsid, c.byref(device)
        )
        == 0
        and device
    )
    user32.FindWindowW.restype = Pointer
    name = "AsioLinkProX-" + str(os.getpid())

    def find():
        return user32.FindWindowW(name, None)

    assert not find()
    result = []
    thread = threading.Thread(
        target=lambda: result.append(call(device, Asio.INIT, Pointer)(None)), daemon=True
    )
    thread.start()
    until = time.monotonic() + 10
    while not find() and time.monotonic() < until:
        time.sleep(0.025)
    hwnd = Pointer(find())
    assert hwnd.value, "missing DAW window"
    assert not user32.IsWindowVisible(hwnd), "the mixer should wait for first setup"
    caption = c.create_unicode_buffer(256)
    user32.GetWindowTextW(hwnd, caption, 256)
    import re

    assert re.fullmatch(
        r"ASIO Link Pro X v\d+\.\d+\.\d+(?:[-+][^ ]+)? - " + re.escape(Path(sys.executable).name),
        caption.value,
        re.IGNORECASE,
    ), caption.value
    # Real DLL, no hardware opened. The first call spans the user's choice.
    user32.FindWindowExW.restype = Pointer
    user32.GetDlgItem.restype = Pointer

    def menu_window():
        dialog_window = Pointer()
        while True:
            dialog_window = Pointer(
                user32.FindWindowExW(None, dialog_window, "#32770", "ASIO Link Pro X")
            )
            if not dialog_window:
                return None
            if user32.IsWindowVisible(dialog_window) and user32.GetDlgItem(
                dialog_window, Control.STRICT_CLOCK
            ):
                return dialog_window

    def wait_menu():
        until = time.monotonic() + 4
        while time.monotonic() < until:
            menu = menu_window()
            if menu and user32.IsWindowEnabled(menu):
                return menu
            time.sleep(0.025)
        raise AssertionError("menu not restored after cancel")

    def cancel_picker(delay, menu=None, selection=0):
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            dialog_window = Pointer()
            while True:
                dialog_window = Pointer(
                    user32.FindWindowExW(None, dialog_window, "#32770", "ASIO Link Pro X")
                )
                if not dialog_window:
                    break
                owner = wintypes.DWORD()
                user32.GetWindowThreadProcessId(dialog_window, c.byref(owner))
                if (
                    owner.value != os.getpid()
                    or not user32.IsWindowVisible(dialog_window)
                    or not user32.GetDlgItem(dialog_window, Control.DRIVER)
                    or user32.GetDlgItem(dialog_window, Control.STRICT_CLOCK)
                ):
                    continue
                assert not user32.IsWindowEnabled(hwnd)
                language = ("Отмена", "Cancel").index(control_text(dialog_window, 2))
                check_picker_language(dialog_window, language)
                assert (
                    user32.SendDlgItemMessageW(
                        dialog_window, Control.DRIVER, WinMsg.COMBO_SELECTION, 0, 0
                    )
                    == selection
                )
                assert bool(
                    user32.IsWindowEnabled(Pointer(user32.GetDlgItem(dialog_window, 1)))
                ) == bool(selection)
                if menu:
                    assert not user32.IsWindowEnabled(menu)
                    assert (
                        user32.SendDlgItemMessageW(
                            dialog_window, Control.WDM, WinMsg.BUTTON_STATE, 0, 0
                        )
                        == 0
                    )
                    switch_open_picker(dialog_window, language, selection)
                else:
                    assert not selection
                    user32.SendMessageW(dialog_window, WinMsg.COMMAND, 1, 0)
                time.sleep(delay)
                assert thread.is_alive() and user32.IsWindow(dialog_window)
                assert user32.PostMessageW(dialog_window, WinMsg.CLOSE, 0, 0)
                thread.join(2)
                assert not thread.is_alive() and result[-1] == 0
                return language
            time.sleep(0.025)
        raise AssertionError("first-run driver picker missing")

    mode = sys.argv[-1]
    language = cancel_picker(3.2)
    if mode == "default":
        # Opening the picker must not pin the machine default.
        assert language == installer_language()
        assert not LANGUAGE_FILE.exists()
    else:
        assert language == SAVED_LANGUAGE[mode]
    menu = wait_menu()
    check_language(menu, language)
    assert user32.SendDlgItemMessageW(menu, Control.WDM, WinMsg.BUTTON_STATE, 0, 0) == 1
    user32.SendDlgItemMessageW(menu, Control.WDM, WinMsg.CLICK, 0, 0)
    selection = int(user32.SendDlgItemMessageW(menu, Control.DRIVER, WinMsg.COMBO_COUNT, 0, 0) > 1)
    assert (
        user32.SendDlgItemMessageW(menu, Control.DRIVER, WinMsg.COMBO_SELECT, selection, 0)
        == selection
    )
    user32.SendDlgItemMessageW(menu, 1, WinMsg.CLICK, 0, 0)
    assert user32.PostMessageW(hwnd, WinMsg.KEYDOWN, VK_F4, 0)
    menu = wait_menu()
    user32.SendDlgItemMessageW(menu, Control.LOOPER, WinMsg.CLICK, 0, 0)  # Pending LOOPER edit.
    message = c.create_string_buffer(124)
    call(device, Asio.GET_ERROR_MESSAGE, Pointer, ret=None)(message)
    assert b"retry" in message.value, message.value
    thread = threading.Thread(
        target=lambda: result.append(call(device, Asio.INIT, Pointer)(None)), daemon=True
    )
    thread.start()
    assert cancel_picker(0.05, menu, selection) == language
    assert wait_menu().value == menu.value and user32.IsWindowEnabled(hwnd)
    assert user32.SendDlgItemMessageW(menu, Control.LOOPER, WinMsg.BUTTON_STATE, 0, 0) == 1
    user32.SendDlgItemMessageW(menu, Control.LOOPER, WinMsg.CLICK, 0, 0)
    assert result == [0, 0] and find() == hwnd.value
    until = time.monotonic() + 5
    user32.ShowWindow(hwnd, 0)
    assert call(device, Asio.CONTROL_PANEL)() == 0
    while not user32.IsWindowVisible(hwnd) and time.monotonic() < until:
        time.sleep(0.025)
    assert user32.IsWindowVisible(hwnd)
    # Closing the independent configuration window must still work.
    pid = wintypes.DWORD()
    user32.GetWindowThreadProcessId(hwnd, c.byref(pid))
    embedded = mode in ("default", "embedded")
    assert (pid.value == os.getpid()) == embedded, (mode, pid.value, os.getpid())
    shared_settings(pid.value, language)
    # Wait for the engine thread, never the test's own process.
    if embedded:
        kernel32.OpenThread.restype = Pointer
        owner = Pointer(
            kernel32.OpenThread(SYNCHRONIZE, False, user32.GetWindowThreadProcessId(hwnd, None))
        )
    else:
        kernel32.OpenProcess.restype = Pointer
        owner = Pointer(kernel32.OpenProcess(SYNCHRONIZE, False, pid.value))
    assert owner.value and user32.PostMessageW(hwnd, WinMsg.CLOSE, 0, 0)
    assert kernel32.WaitForSingleObject(owner, 5000) == 0
    kernel32.CloseHandle(owner)
    until = time.monotonic() + 5
    while find() and time.monotonic() < until:
        time.sleep(0.025)
    assert not find()
    assert (
        call(device, Asio.RELEASE)() == 0
        and call(factory, Asio.RELEASE)() == 0
        and dll.DllCanUnloadNow() == 0
    )


class Startup(c.Structure):
    _fields_ = [
        ("cb", wintypes.DWORD),
        ("reserved", Pointer),
        ("desktop", wintypes.LPWSTR),
        ("title", Pointer),
        ("values", wintypes.DWORD * 8),
        ("show", wintypes.WORD),
        ("count", wintypes.WORD),
        ("bytes", Pointer),
        ("stdin", Pointer),
        ("stdout", Pointer),
        ("stderr", Pointer),
    ]


class Process(c.Structure):
    _fields_ = [
        ("handle", Pointer),
        ("thread", Pointer),
        ("pid", wintypes.DWORD),
        ("tid", wintypes.DWORD),
    ]


def main(mode="default"):
    release = Path(os.environ["CARGO_TARGET_DIR"]) / "release"
    with tempfile.TemporaryDirectory(prefix="asio-window-") as name:
        sandbox_dir = Path(name)
        shutil.copy(release / "asio-desktop.exe", sandbox_dir / "ASIO Link Pro X.exe")
        shutil.copy(release / "asio_link_driver.dll", sandbox_dir / "asio_link_driver.dll")
        os.environ["LOCALAPPDATA"] = name
        (sandbox_dir / "AsioLinkRust").mkdir()
        # A first launch has no preference file. Upgrades keep either saved choice.
        if mode != "default":
            (sandbox_dir / "AsioLinkRust" / "Engine.txt").write_bytes(
                {"embedded": b"1", "external": b"0"}[mode]
            )
            (sandbox_dir / LANGUAGE_FILE).write_bytes(LANGUAGE_CODES[SAVED_LANGUAGE[mode]])
        if os.environ.get("ASIO_TEST_GITHUB") != "1":
            (sandbox_dir / "AsioLinkRust" / "Updates.txt").write_bytes(b"0")
        desktop = "ASIO-test-" + uuid.uuid4().hex
        user32.CreateDesktopW.restype = Pointer
        desktop_handle = user32.CreateDesktopW(
            desktop, None, None, 0, DESKTOP_ALL_SPECIFIC_RIGHTS, None
        )
        if not desktop_handle:
            raise c.WinError(c.get_last_error())
        try:
            startup_info = Startup()
            startup_info.cb = c.sizeof(startup_info)
            startup_info.desktop = desktop
            process_info = Process()
            args = c.create_unicode_buffer(
                subprocess.list2cmdline(
                    [sys.executable, "-B", str(Path(__file__).resolve()), "worker", mode]
                )
            )
            if not kernel32.CreateProcessW(
                sys.executable,
                args,
                None,
                None,
                False,
                subprocess.CREATE_NO_WINDOW,
                None,
                name,
                c.byref(startup_info),
                c.byref(process_info),
            ):
                raise c.WinError(c.get_last_error())
            kernel32.CloseHandle(Pointer(process_info.thread))
            code = wintypes.DWORD()
            assert kernel32.WaitForSingleObject(Pointer(process_info.handle), 75000) == 0
            assert kernel32.GetExitCodeProcess(Pointer(process_info.handle), c.byref(code))
            kernel32.CloseHandle(Pointer(process_info.handle))
            assert code.value == 0, (
                (sandbox_dir / "error.txt").read_text()
                if (sandbox_dir / "error.txt").exists()
                else code.value
            )
        finally:
            user32.CloseDesktop(Pointer(desktop_handle))
    if os.environ.get("ASIO_TEST_RESUME_EXE"):
        print("PASS: DAW reconnected after cancelled close and first setup started ASIO")
        return
    print(
        f"PASS: engine mode {mode}, DAW and standalone settings sync, pending edits and persistence"
    )
    print("PASS: language in the open driver picker, DAW and standalone menus, and after restart")
    print("PASS: About opens and closes in both languages")
    print("PASS: startup update preference shared between DAW and standalone")
    print(
        "PASS: first init waits for driver selection, cancel and retry, one DAW window, controlPanel and COM release"
    )


if __name__ == "__main__":
    if len(sys.argv) > 1:
        try:
            worker()
        except BaseException:
            import traceback

            Path("error.txt").write_text(traceback.format_exc())
            raise
    else:
        main()
        if not os.environ.get("ASIO_TEST_RESUME_EXE"):
            main("external")
            main("embedded")
