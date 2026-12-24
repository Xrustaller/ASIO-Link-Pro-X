"""Exercise the real DLL and UI on an isolated Win32 desktop without audio or registration."""
import ctypes as c
from ctypes import wintypes as w
import os, shutil, sys, tempfile, time, threading, uuid, winreg
from pathlib import Path
import subprocess

u=c.WinDLL("user32",use_last_error=True)
k=c.WinDLL("kernel32",use_last_error=True)
P=c.c_void_p
I=c.c_int32

LANGUAGE_FILE=Path("AsioLinkRust")/"Language.txt"
LANGUAGE_CODES=(b"ru",b"en")
SAVED_LANGUAGE={"embedded":1,"external":0}

def installer_language():
    # Read the x64 installer default without modifying the machine registry.
    try:
        with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE,r"Software\ASIO Link Pro X") as key:
            code,kind=winreg.QueryValueEx(key,"Language")
    except FileNotFoundError:
        return 0  # Portable build without an installer.
    if kind!=winreg.REG_SZ:return 0
    return 0 if code.strip().lower()=="ru" else 1

def control_text(win,item):
    buf=c.create_unicode_buffer(128)
    u.GetDlgItemTextW(win,item,buf,len(buf))
    return buf.value

def check_language(menu,lang):
    assert u.SendDlgItemMessageW(menu,15,0x147,0,0)==lang
    assert control_text(menu,85)==('Язык','Language')[lang]

def check_picker_language(dlg,lang):
    assert control_text(dlg,90)==('Выберите ASIO-драйвер.','Select an ASIO driver.')[lang]
    assert control_text(dlg,20)==('Включить ASIOVADPRO','Enable ASIOVADPRO')[lang]
    assert control_text(dlg,1)==('ОК','OK')[lang]
    assert control_text(dlg,2)==('Отмена','Cancel')[lang]
    count=u.SendDlgItemMessageW(dlg,10,0x146,0,0)
    prompt=c.create_unicode_buffer(128)
    assert 0<u.SendDlgItemMessageW(dlg,10,0x149,0,0)<len(prompt)
    u.SendDlgItemMessageW(dlg,10,0x148,0,prompt)
    labels=(('ASIO-драйверы x64 не найдены','No x64 ASIO drivers found'),
            ('Выберите ASIO x64','Select ASIO x64'))
    assert prompt.value==labels[count>1][lang]

def switch_open_picker(dlg,lang,selection):
    # Deliver the settings notification to this dialog alone. Its DAW thread
    # must work even when the mixer has not processed the broadcast yet.
    msg=u.RegisterWindowMessageW("ASIO.Link.Pro.X.SettingsChanged.1")
    assert msg
    count=u.SendDlgItemMessageW(dlg,10,0x146,0,0)
    for language in (1-lang,lang):
        LANGUAGE_FILE.write_bytes(LANGUAGE_CODES[language])
        u.SendMessageW(dlg,msg,0,0)
        check_picker_language(dlg,language)
        assert u.SendDlgItemMessageW(dlg,10,0x146,0,0)==count
        assert u.SendDlgItemMessageW(dlg,10,0x147,0,0)==selection
        assert u.SendDlgItemMessageW(dlg,20,0xf0,0,0)==0
        assert bool(u.IsWindowEnabled(P(u.GetDlgItem(dlg,1))))==bool(selection)

def shared_settings(daw_pid,lang):
    # This desktop and LOCALAPPDATA are private to the test.
    u.FindWindowExW.restype=P
    u.GetDlgItem.restype=P
    def wait_for(check):
        deadline=time.monotonic()+6
        while time.monotonic()<deadline:
            result=check()
            if result:return result
            time.sleep(.025)
        raise AssertionError("settings did not synchronize")
    def dialog(pid):
        win=P()
        while True:
            win=P(u.FindWindowExW(None,win,"#32770","ASIO Link Pro X"))
            if not win:return None
            owner=w.DWORD()
            u.GetWindowThreadProcessId(win,c.byref(owner))
            if owner.value==pid and u.IsWindowVisible(win) and u.GetDlgItem(win,27):return win
    def checked(win,item):
        return u.SendDlgItemMessageW(win,item,0xf0,0,0)==1
    def click(win,item):
        u.SendDlgItemMessageW(win,item,0xf5,0,0)
    def wait_modal(title,items):
        # FindWindowW can see the dialog before Windows creates its children.
        def ready():
            win=P(u.FindWindowW("#32770",title))
            if win and u.IsWindowVisible(win) and all(u.GetDlgItem(win,item) for item in items):
                return win
        return wait_for(ready)
    def about(settings,language):
        before=checked(settings,33)
        assert u.PostMessageW(P(u.GetDlgItem(settings,58)),0xf5,0,0)
        title=('Режимы движка','Engine modes')[language]
        info=wait_modal(title,(100,1))
        body=c.create_unicode_buffer(512)
        u.GetDlgItemTextW(info,100,body,len(body))
        assert ('Отдельный процесс','Separate process')[language] in body.value
        assert body.value.count('+')==body.value.count('−')==2
        click(info,1)
        wait_for(lambda:not u.IsWindow(info) and u.IsWindowEnabled(settings))
        assert checked(settings,33)==before
        assert u.PostMessageW(P(u.GetDlgItem(settings,56)),0xf5,0,0)
        title=('О программе','About')[language]
        win=wait_modal(title,(301,302,303,304,1))
        label=c.create_unicode_buffer(32)
        u.GetDlgItemTextW(win,304,label,len(label))
        assert label.value==('Поддержать','Donate')[language]
        click(win,1)
        wait_for(lambda:not u.IsWindow(win) and u.IsWindowEnabled(settings))
    daw=wait_for(lambda:dialog(daw_pid))
    check_language(daw,lang)
    online=os.environ.get('ASIO_TEST_GITHUB')=='1'
    assert checked(daw,31)==online
    if online:
        def status(window,item=72):
            buf=c.create_unicode_buffer(128)
            u.GetDlgItemTextW(window,item,buf,128)
            return buf.value
        def released(window):
            return ('Обновлений нет' in status(window) or 'Up to date' in status(window)
                    or 'GitHub' in status(window,57))
        wait_for(lambda:released(daw))
        click(daw,31)
    command=[str(Path.cwd()/"ASIO Link Pro X.exe")]
    proc=subprocess.Popen(command)
    try:
        main=P(wait_for(lambda:u.FindWindowW("AsioRustDesktopX64",None)))
        other=wait_for(lambda:dialog(proc.pid))
        check_language(other,lang)
        embedded=daw_pid==os.getpid()
        assert checked(daw,33)==checked(other,33)==embedded
        click(other,33)
        wait_for(lambda:checked(daw,33)!=embedded)
        click(daw,33)
        wait_for(lambda:checked(other,33)==embedded)
        assert (Path.cwd()/"AsioLinkRust"/"Engine.txt").read_bytes()==(b"1" if embedded else b"0")
        assert not checked(other,31)
        if online:
            assert ' · ' not in status(other) and 'GitHub' not in status(other,57)
            click(other,57)
            wait_for(lambda:released(other))
            assert not checked(other,31)
        click(other,31)
        wait_for(lambda:checked(daw,31))
        saved_check=Path.cwd()/"AsioLinkRust"/"Updates.txt"
        assert saved_check.read_bytes()==b"1"
        click(daw,31)
        wait_for(lambda:not checked(other,31))
        assert saved_check.read_bytes()==b"0"
        # Language updates must not discard unsaved controls either.
        click(other,25)
        about(other,lang)
        u.SendDlgItemMessageW(daw,15,0x14e,1-lang,0)
        u.SendMessageW(daw,0x111,15|(1<<16),0)
        wait_for(lambda:u.SendDlgItemMessageW(other,15,0x147,0,0)==1-lang)
        assert LANGUAGE_FILE.read_bytes()==LANGUAGE_CODES[1-lang]
        check_language(other,1-lang)
        about(daw,1-lang)
        assert checked(other,25)
        # A local edit must survive an incoming update.
        assert checked(daw,32) and checked(other,32)
        click(daw,32)
        click(daw,27)
        click(daw,1)
        wait_for(lambda:checked(other,27) and not checked(other,32))
        assert checked(other,25)
        u.PostMessageW(P(u.FindWindowW("AsioLinkProX-"+str(os.getpid()),None)),0x100,115,0)
        restored=wait_for(lambda:dialog(daw_pid))
        assert not checked(restored,25)
        click(other,1)
        wait_for(lambda:not dialog(proc.pid))
        wait_for(lambda:checked(restored,25))
        assert checked(restored,25) and checked(restored,27)
        saved=(Path.cwd()/"AsioLinkRust"/"Tool.bin").read_bytes()
        assert saved[23]==saved[25]==1
        assert not checked(restored,32) and saved[24]==2
        # A DAW owns its session. Its menu button must only dismiss the dialog.
        assert control_text(restored,59)==('Закрыть меню','Close menu')[1-lang]
        click(restored,59)
        wait_for(lambda:not dialog(daw_pid))
        assert u.FindWindowW("AsioLinkProX-"+str(os.getpid()),None)
        assert not u.GetWindowLongW(main,-16) & 0x20000
        for zoom in (True,False):
            assert u.PostMessageW(main,0xa3,2,0)
            wait_for(lambda:bool(u.IsZoomed(main))==zoom)
        # Escape closes the menu. Only the explicit exit button quits.
        assert u.PostMessageW(main,0x100,115,0)
        menu=wait_for(lambda:dialog(proc.pid))
        assert control_text(menu,59)==('Выход','Exit')[1-lang]
        assert u.PostMessageW(P(u.GetDlgItem(menu,59)),0x100,27,0)
        wait_for(lambda:not dialog(proc.pid))
        assert proc.poll() is None
        assert u.PostMessageW(main,0x100,115,0)
        click(wait_for(lambda:dialog(proc.pid)),59)
        assert proc.wait(timeout=5)==0
        # A fresh process must load the saved language without a change notification.
        proc=subprocess.Popen(command)
        main=P(wait_for(lambda:u.FindWindowW("AsioRustDesktopX64",None)))
        assert u.PostMessageW(main,0x100,115,0)
        menu=wait_for(lambda:dialog(proc.pid))
        check_language(menu,1-lang)
        click(menu,59)
        assert proc.wait(timeout=5)==0
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait()

def worker():
    if os.environ.get("ASIO_TEST_RESUME_EXE"):
        result=subprocess.run([os.environ["ASIO_TEST_RESUME_EXE"],"--exact","tests::recovery::resume_after_cancel","--nocapture"],
            cwd=Path(__file__).resolve().parents[1], capture_output=True, timeout=25)
        assert not result.returncode and b"1 passed" in result.stdout,(result.stdout,result.stderr)
        return
    def guid(s):
        return (c.c_uint8*16).from_buffer_copy(uuid.UUID(s).bytes_le)
    def call(obj,i,*args,ret=I):
        v=c.cast(obj,c.POINTER(c.POINTER(P)))[0]
        f=c.WINFUNCTYPE(ret,P,*args)(v[i])
        return lambda *a:f(obj,*a)
    dll=c.WinDLL(str(Path.cwd()/"asio_link_driver.dll"))
    cls=guid('7a8e54f6-fd54-4464-91e0-e84b6b5fb0ac')
    fac=guid('00000001-0000-0000-c000-000000000046')
    factory=P()
    assert dll.DllGetClassObject(cls,fac,c.byref(factory))==0
    device=P()
    assert call(factory,3,P,P,P)(None,cls,c.byref(device))==0 and device
    u.FindWindowW.restype=P
    name="AsioLinkProX-"+str(os.getpid())
    def find():
        return u.FindWindowW(name,None)
    assert not find()
    result=[]
    thread=threading.Thread(target=lambda:result.append(call(device,3,P)(None)),daemon=True)
    thread.start()
    until=time.monotonic()+10
    while not find() and time.monotonic()<until:
        time.sleep(.025)
    hwnd=P(find())
    assert hwnd.value,"missing DAW window"
    assert not u.IsWindowVisible(hwnd), "the mixer should wait for first setup"
    caption=c.create_unicode_buffer(256)
    u.GetWindowTextW(hwnd,caption,256)
    import re
    assert re.fullmatch(r'ASIO Link Pro X v\d+\.\d+\.\d+(?:[-+][^ ]+)? - '+re.escape(Path(sys.executable).name),caption.value,re.I),caption.value
    # Real DLL, no hardware opened. The first call spans the user's choice.
    u.FindWindowExW.restype=P
    u.GetDlgItem.restype=P
    def menu_window():
        dlg=P()
        while True:
            dlg=P(u.FindWindowExW(None,dlg,"#32770","ASIO Link Pro X"))
            if not dlg:return None
            if u.IsWindowVisible(dlg) and u.GetDlgItem(dlg,27):return dlg
    def wait_menu():
        until=time.monotonic()+4
        while time.monotonic()<until:
            menu=menu_window()
            if menu and u.IsWindowEnabled(menu):return menu
            time.sleep(.025)
        raise AssertionError("menu not restored after cancel")
    def cancel_picker(delay,menu=None,selection=0):
        deadline=time.monotonic()+5
        while time.monotonic()<deadline:
            dlg=P()
            while True:
                dlg=P(u.FindWindowExW(None,dlg,"#32770","ASIO Link Pro X"))
                if not dlg:break
                owner=w.DWORD()
                u.GetWindowThreadProcessId(dlg,c.byref(owner))
                if (owner.value!=os.getpid() or not u.IsWindowVisible(dlg)
                    or not u.GetDlgItem(dlg,10) or u.GetDlgItem(dlg,27)):continue
                assert not u.IsWindowEnabled(hwnd)
                lang=('Отмена','Cancel').index(control_text(dlg,2))
                check_picker_language(dlg,lang)
                assert u.SendDlgItemMessageW(dlg,10,0x147,0,0)==selection
                assert bool(u.IsWindowEnabled(P(u.GetDlgItem(dlg,1))))==bool(selection)
                if menu:
                    assert not u.IsWindowEnabled(menu)
                    assert u.SendDlgItemMessageW(dlg,20,0xf0,0,0)==0
                    switch_open_picker(dlg,lang,selection)
                else:
                    assert not selection
                    u.SendMessageW(dlg,0x111,1,0)
                time.sleep(delay)
                assert thread.is_alive() and u.IsWindow(dlg)
                assert u.PostMessageW(dlg,16,0,0)
                thread.join(2)
                assert not thread.is_alive() and result[-1]==0
                return lang
            time.sleep(.025)
        raise AssertionError("first-run driver picker missing")
    mode=sys.argv[-1]
    lang=cancel_picker(3.2)
    if mode=='default':
        # Opening the picker must not pin the machine default.
        assert lang==installer_language()
        assert not LANGUAGE_FILE.exists()
    else:
        assert lang==SAVED_LANGUAGE[mode]
    menu=wait_menu()
    check_language(menu,lang)
    assert u.SendDlgItemMessageW(menu,20,0xf0,0,0)==1
    u.SendDlgItemMessageW(menu,20,0xf5,0,0)
    selection=int(u.SendDlgItemMessageW(menu,10,0x146,0,0)>1)
    assert u.SendDlgItemMessageW(menu,10,0x14e,selection,0)==selection
    u.SendDlgItemMessageW(menu,1,0xf5,0,0)
    assert u.PostMessageW(hwnd,0x100,115,0)
    menu=wait_menu()
    u.SendDlgItemMessageW(menu,25,0xf5,0,0)  # Pending LOOPER edit.
    message=c.create_string_buffer(124)
    call(device,6,P,ret=None)(message)
    assert b"retry" in message.value,message.value
    thread=threading.Thread(target=lambda:result.append(call(device,3,P)(None)),daemon=True)
    thread.start()
    assert cancel_picker(.05,menu,selection)==lang
    assert wait_menu().value==menu.value and u.IsWindowEnabled(hwnd)
    assert u.SendDlgItemMessageW(menu,25,0xf0,0,0)==1
    u.SendDlgItemMessageW(menu,25,0xf5,0,0)
    assert result==[0,0] and find()==hwnd.value
    until=time.monotonic()+5
    u.ShowWindow(hwnd,0)
    assert call(device,21)()==0
    while not u.IsWindowVisible(hwnd) and time.monotonic()<until: time.sleep(.025)
    assert u.IsWindowVisible(hwnd)
    # Closing the independent configuration window must still work.
    pid=w.DWORD()
    u.GetWindowThreadProcessId(hwnd,c.byref(pid))
    embedded=mode in ('default','embedded')
    assert (pid.value==os.getpid())==embedded,(mode,pid.value,os.getpid())
    shared_settings(pid.value,lang)
    # Wait for the engine thread, never the test's own process.
    if embedded:
        k.OpenThread.restype=P
        owner=P(k.OpenThread(0x100000,False,u.GetWindowThreadProcessId(hwnd,None)))
    else:
        k.OpenProcess.restype=P
        owner=P(k.OpenProcess(0x100000,False,pid.value))
    assert owner.value and u.PostMessageW(hwnd,16,0,0)
    assert k.WaitForSingleObject(owner,5000)==0
    k.CloseHandle(owner)
    until=time.monotonic()+5
    while find() and time.monotonic()<until:time.sleep(.025)
    assert not find()
    assert call(device,2)()==0 and call(factory,2)()==0 and dll.DllCanUnloadNow()==0

class Startup(c.Structure):
    _fields_=[('cb',w.DWORD),('reserved',P),('desktop',w.LPWSTR),('title',P),
              ('values',w.DWORD*8),('show',w.WORD),('count',w.WORD),
              ('bytes',P),('stdin',P),('stdout',P),('stderr',P)]
class Process(c.Structure):
    _fields_=[('handle',P),('thread',P),('pid',w.DWORD),('tid',w.DWORD)]

def main(mode='default'):
    release=Path(os.environ['CARGO_TARGET_DIR'])/'release'
    with tempfile.TemporaryDirectory(prefix='asio-window-') as name:
        d=Path(name)
        shutil.copy(release/'asio-desktop.exe',d/'ASIO Link Pro X.exe')
        shutil.copy(release/'asio_link_driver.dll',d/'asio_link_driver.dll')
        os.environ['LOCALAPPDATA']=name
        (d/'AsioLinkRust').mkdir()
        # A first launch has no preference file. Upgrades keep either saved choice.
        if mode!='default':
            (d/'AsioLinkRust'/'Engine.txt').write_bytes({'embedded':b'1','external':b'0'}[mode])
            (d/LANGUAGE_FILE).write_bytes(LANGUAGE_CODES[SAVED_LANGUAGE[mode]])
        if os.environ.get('ASIO_TEST_GITHUB')!='1':
            (d/'AsioLinkRust'/'Updates.txt').write_bytes(b"0")
        desktop='ASIO-test-'+uuid.uuid4().hex
        u.CreateDesktopW.restype=P
        desk=u.CreateDesktopW(desktop,None,None,0,0x1ff,None)
        if not desk:raise c.WinError(c.get_last_error())
        try:
            si=Startup()
            si.cb=c.sizeof(si)
            si.desktop=desktop
            pi=Process()
            args=c.create_unicode_buffer(subprocess.list2cmdline([sys.executable,'-B',str(Path(__file__).resolve()),'worker',mode]))
            if not k.CreateProcessW(sys.executable,args,None,None,False,0x08000000,None,name,c.byref(si),c.byref(pi)):
                raise c.WinError(c.get_last_error())
            k.CloseHandle(P(pi.thread))
            code=w.DWORD()
            assert k.WaitForSingleObject(P(pi.handle),75000)==0
            assert k.GetExitCodeProcess(P(pi.handle),c.byref(code))
            k.CloseHandle(P(pi.handle))
            assert code.value==0,(d/'error.txt').read_text() if (d/'error.txt').exists() else code.value
        finally:
            u.CloseDesktop(P(desk))
    if os.environ.get("ASIO_TEST_RESUME_EXE"):
        print("PASS: DAW reconnected after cancelled close and first setup started ASIO")
        return
    print(f"PASS: engine mode {mode}, DAW and standalone settings sync, pending edits and persistence")
    print("PASS: language in the open driver picker, DAW and standalone menus, and after restart")
    print("PASS: About opens and closes in both languages")
    print("PASS: startup update preference shared between DAW and standalone")
    print("PASS: first init waits for driver selection, cancel and retry, one DAW window, controlPanel and COM release")
if __name__=="__main__":
    if len(sys.argv)>1:
        try:worker()
        except BaseException:
            import traceback
            Path("error.txt").write_text(traceback.format_exc())
            raise
    else:
        main()
        if not os.environ.get("ASIO_TEST_RESUME_EXE"):
            main('external')
            main('embedded')
