"""Private COM class factory, never register or load a physical driver."""
import os
import ctypes as c
from pathlib import Path
import uuid,sys
def guid(s):
    return (c.c_uint8*16).from_buffer_copy(uuid.UUID(s).bytes_le)
P=c.c_void_p
I=c.c_int32
def call(obj,i,*args):
    v=c.cast(obj,c.POINTER(c.POINTER(P)))[0]
    f=c.WINFUNCTYPE(I,P,*args)(v[i])
    return lambda *a:f(obj,*a)
dll=c.WinDLL(str(Path(os.environ.get('CARGO_TARGET_DIR',Path(__file__).resolve().parents[1]/'target'))/'release/asio_link_driver.dll'))
cls=guid('7a8e54f6-fd54-4464-91e0-e84b6b5fb0ac')
fac=guid('00000001-0000-0000-c000-000000000046')
factory=P()
assert dll.DllGetClassObject(cls,fac,c.byref(factory))==0
device=P()
rc=call(factory,3,P,P,P)(None,cls,c.byref(device))
if sys.argv[1] in ('daw','negotiate','hardware','idle','switch','resume','first','again','late','retry',
                    'secondary','secondary_gap','secondary_busy'):
    import time
    assert rc==0 and device
    # Let the parent publish or replace the invitation after the factory returns.
    marker=Path(sys.argv[2])
    def signal_ready():
        # Publish only after closing the handle. On Windows the host may
        # acknowledge immediately by deleting the marker.
        pending=marker.with_name(marker.name+".pending")
        pending.touch(exist_ok=False)
        pending.rename(marker)
    signal_ready()
    if sys.argv[1]=='retry':
        # The saved device failed to open. init must not wait on the notice.
        ui=c.WinDLL("user32")
        ui.FindWindowW.restype=P
        deadline=time.monotonic()+5
        while time.monotonic()<deadline:
            notice=P(ui.FindWindowW("#32770","ASIO Link Pro X"))
            if notice and ui.GetDlgItem(notice,100):
                assert call(device,3,P)(None)==0
                assert ui.PostMessageW(notice,16,0,0)
                break
            time.sleep(.01)
        else: raise AssertionError("missing driver failure notice")
    until=time.monotonic()+6
    while marker.exists() and time.monotonic()<until:
        time.sleep(.005)
    assert not marker.exists()
    if sys.argv[1] in ('first','again','late','retry'):
        import threading
        u=c.WinDLL("user32")
        u.FindWindowW.restype=P
        u.FindWindowExW.restype=P
        u.GetDlgItem.restype=P
        main=P(u.FindWindowW("AsioLinkProX-"+str(os.getpid()),None))
        assert main
        result=[]
        def initialize():
            init=threading.Thread(target=lambda:result.append(call(device,3,P)(None)),daemon=True)
            init.start()
            deadline=time.monotonic()+6
            submitted=None
            while init.is_alive() and time.monotonic()<deadline:
                dlg=P()
                while True:
                    dlg=P(u.FindWindowExW(None,dlg,"#32770","ASIO Link Pro X"))
                    if not dlg:break
                    if u.IsWindowVisible(dlg) and u.GetDlgItem(dlg,10) and not u.GetDlgItem(dlg,27):
                        break
                if dlg:
                    assert sys.argv[1] not in ('again','late'), "saved driver prompted again"
                    assert not u.IsWindowEnabled(main)
                    if sys.argv[1]=='retry':
                        assert u.SendDlgItemMessageW(dlg,10,0x147,0,0)==1
                        assert u.IsWindowEnabled(P(u.GetDlgItem(dlg,1)))
                    assert u.SendDlgItemMessageW(dlg,10,0x14e,1,0)==1
                    u.SendMessageW(dlg,0x111,10|(1<<16),0)
                    assert u.IsWindowEnabled(P(u.GetDlgItem(dlg,1)))
                    submitted=time.monotonic()
                    assert u.PostMessageW(dlg,0x111,1,0)
                    break
                time.sleep(.02)
            init.join(4)
            assert not init.is_alive()
            return submitted
        submitted=initialize()
        if sys.argv[1]=='first' and submitted is not None:
            # The probe rejects the first selection because its device vanished.
            elapsed=time.monotonic()-submitted
            assert result==[0] and elapsed<1.5, ("stale selection",result,elapsed)
            result.clear()
            assert initialize() is not None
        assert result==[1],(sys.argv[1],result)
        rate=c.c_double()
        assert call(device,13,P)(c.byref(rate))==0 and rate.value==48000
        sizes=[I() for _ in range(4)]
        assert call(device,11,P,P,P,P)(*[c.byref(x) for x in sizes])==0 and sizes[2].value==256
        # Keep the DAW alive until the host finishes dispatching timer messages.
        signal_ready()
        deadline=time.monotonic()+4
        while marker.exists() and time.monotonic()<deadline:
            time.sleep(.005)
        assert not marker.exists()
        assert call(device,2)()==0 and call(factory,2)()==0
        sys.exit(0)
    if sys.argv[1] in ('secondary_gap','secondary_busy'):
        assert call(device,3,P)(None)==0, "init accepted a retired secondary pipe"
        assert call(device,13,P)(c.byref(c.c_double()))!=0
        assert call(device,9,P,P)(c.byref(I()),c.byref(I()))!=0
        signal_ready()
        until=time.monotonic()+6
        while marker.exists() and time.monotonic()<until:
            time.sleep(.005)
        assert not marker.exists()
    assert call(device,3,P)(None)==1
    class Buffer(c.Structure):
        _fields_=[('input',I),('index',I),('halves',P*2)]
    lanes=(Buffer*2)(Buffer(1,2),Buffer(0,7))
    received=[]
    released_after_close=[]
    @c.WINFUNCTYPE(None,I,I)
    def process(half,direct):
        src,dst=[c.c_double.from_address(l.halves[half]) for l in lanes]
        dst.value=src.value*.5
        received.append(src.value)
        if sys.argv[1]=='daw' and len(received)==3:
            # The host deletes the marker after queuing a reset and closing the pipe.
            signal_ready()
            deadline=time.monotonic()+4
            while marker.exists() and time.monotonic()<deadline:
                time.sleep(.002)
            released_after_close.append(not marker.exists())
    messages=[]
    updates=[]
    rates=[]
    sizes_seen=[]
    @c.WINFUNCTYPE(None,c.c_double)
    def rate_changed(hz):
        rates.append(hz)
    @c.WINFUNCTYPE(I,I,I,P,P)
    def message(selector,value,ptr,opt):
        if selector==6:
            a,b=I(),I()
            updates.append((call(device,10,P,P)(c.byref(a),c.byref(b)),a.value,b.value))
        messages.append(selector)
        if sys.argv[1]=='switch' and len(messages)==1:
            return 0
        if selector==4:
            sizes_seen.append(value)
            return int(value==512)  # Reject 128 to exercise the reset fallback.
        return 1
    callbacks=(P*4)(c.cast(process,P),c.cast(rate_changed,P),c.cast(message,P),None)
    if sys.argv[1] in ('secondary','secondary_gap','secondary_busy'):
        sizes=[I() for _ in range(4)]
        rate=c.c_double()
        assert call(device,11,P,P,P,P)(*[c.byref(x) for x in sizes])==0
        assert call(device,13,P)(c.byref(rate))==0
        actual=rate.value,sizes[2].value
        assert actual==(44100,512),actual
        assert call(device,19,P,I,I,P)(lanes,2,512,callbacks)==0
        assert call(device,7)()==0
        until=time.monotonic()+4
        while not received and time.monotonic()<until:
            time.sleep(.002)
        assert call(device,8)()==0 and call(device,20)()==0
        assert received==[1.] and not messages and not rates,(received,messages,rates)
        assert call(device,2)()==0 and call(factory,2)()==0
        sys.exit(0)
    if sys.argv[1]=='resume':
        u=c.WinDLL("user32")
        u.FindWindowExW.restype=P
        u.GetLastActivePopup.restype=P
        name="AsioLinkProX-"+str(os.getpid())
        win=P(u.FindWindowExW(None,None,name,None))
        assert win
        for i in range(2):
            assert call(device,19,P,I,I,P)(lanes,2,256,callbacks)==0
            assert call(device,7)()==0
            until=time.monotonic()+4
            while len(received)<=i and time.monotonic()<until:time.sleep(.005)
            assert received==[1.]*(i+1),received
            assert call(device,8)()==0 and call(device,20)()==0
            assert call(device,2)()==0
            if i:break
            released=time.monotonic()
            while time.monotonic()-released<6:
                popup=u.GetLastActivePopup(win)
                if popup and popup!=win.value and not u.IsWindowEnabled(win):break
                time.sleep(.01)
            else:raise AssertionError("missing close confirmation")
            time.sleep(max(0,3-(time.monotonic()-released)))
            assert u.PostMessageW(P(popup),0x111,2,0)
            until=time.monotonic()+2
            while not u.IsWindowEnabled(win) and time.monotonic()<until:time.sleep(.01)
            assert u.IsWindowEnabled(win)
            device=P()
            assert call(factory,3,P,P,P)(None,cls,c.byref(device))==0
            start=time.monotonic()
            assert call(device,3,P)(None)==1
            assert time.monotonic()-start<2
            assert u.FindWindowExW(None,None,name,None)==win.value
            assert not u.FindWindowExW(None,win,name,None)
        assert call(factory,2)()==0
        sys.exit(0)
    if sys.argv[1] in ('idle','switch'):
        def wait_for(check):
            deadline=time.monotonic()+8
            while not check() and time.monotonic()<deadline:
                time.sleep(.002)
            assert check(), (messages,received)
    if sys.argv[1]=='idle':
        # The DAW keeps its COM object, but the card changes format after
        # disposeBuffers, when no callback thread can deliver reset notices.
        def next_stage():
            signal_ready()
            wait_for(lambda:not marker.exists())
        def check_retired():
            assert call(device,13,P)(c.byref(rate))!=0, "retired sample rate still available"
            assert call(device,11,P,P,P,P)(*[c.byref(x) for x in sizes])!=0
            assert call(device,19,P,I,I,P)(lanes,2,512,callbacks)!=0
        for i,(hz,frames) in enumerate([(48000,256),(48000,512),(44100,512),(48000,512)]):
            if i==2:
                next_stage()
                assert call(device,3,P)(None)==0
                assert call(device,13,P)(c.byref(c.c_double()))!=0
            if i:
                next_stage()
                assert call(device,3,P)(None)==1
            sizes=[I() for _ in range(4)]
            rate=c.c_double()
            assert call(device,11,P,P,P,P)(*[c.byref(x) for x in sizes])==0
            assert call(device,13,P)(c.byref(rate))==0
            actual=rate.value,sizes[2].value
            assert actual==(hz,frames),(actual,(hz,frames))
            assert call(device,19,P,I,I,P)(lanes,2,frames,callbacks)==0
            assert call(device,7)()==0
            wait_for(lambda:len(received)==2*i+1)
            # A redundant init while running must not wait on the audio worker.
            assert call(device,3,P)(None)==1
            next_stage()
            wait_for(lambda:len(received)==2*i+2)
            assert call(device,8)()==0
            if i==3:
                next_stage()
            assert call(device,20)()==0
            if i==2:
                assert call(device,14,c.c_double)(48000)==-997
                check_retired()
            if i==3:
                check_retired()
            assert received==[1.,0.]*(i+1),received
            assert not messages and not rates,(messages,rates)
        assert call(device,2)()==0 and call(factory,2)()==0
        sys.exit(0)
    if sys.argv[1]=='switch':
        sizes=[I() for _ in range(4)]
        hz=c.c_double()
        for i in range(3):
            if i==2:
                # The replacement is still opening when disposeBuffers returns.
                assert call(device,13,P)(c.byref(hz))!=0
                assert call(device,11,P,P,P,P)(*[c.byref(x) for x in sizes])!=0
                assert call(device,19,P,I,I,P)(lanes,2,256,callbacks)!=0
                wait_for(lambda:call(device,3,P)(None)==1)
            frames=512 if i==2 else 256
            assert call(device,11,P,P,P,P)(*[c.byref(x) for x in sizes])==0
            assert sizes[2].value==frames,sizes[2].value
            assert call(device,13,P)(c.byref(hz))==0 and hz.value==(44100 if i==2 else 48000)
            assert call(device,19,P,I,I,P)(lanes,2,frames,callbacks)==0
            assert call(device,7)()==0
            wait_for(lambda:len(messages)==i+2)
            assert call(device,8)()==0
            assert call(device,20)()==0
        # Both requested hardware and fallback failed.
        assert call(device,3,P)(None)==0
        assert call(device,13,P)(c.byref(hz))!=0
        assert call(device,19,P,I,I,P)(lanes,2,512,callbacks)!=0
        assert messages==[3,3,3,3],messages
        assert received==[1.]*3,received
        assert call(device,2)()==0
        assert call(factory,2)()==0
        sys.exit(0)
    if sys.argv[1]=='hardware':
        import faulthandler
        faulthandler.enable()
        # The card stops delivering callbacks before announcing its new format.
        # Keep the same COM object and rebuild the DAW's buffers on its owner thread.
        formats=[(48000,256),(48000,512),(44100,512),(44100,512),(48000,128)]
        expected=[[4],[4,3],[4,3,3],[4,3,3,4,3],[4,3,3,4,3]]
        for i,(hz,frames) in enumerate(formats):
            print("Hardware reset",i,hz,frames,messages,rates,flush=True)
            if i==4:
                # A full COM reinitialization must see the replacement ticket too.
                assert call(device,2)()==0
                device=P()
                assert call(factory,3,P,P,P)(None,cls,c.byref(device))==0
                assert call(device,3,P)(None)==1
            sizes=[I() for _ in range(4)]
            rate=c.c_double()
            assert call(device,11,P,P,P,P)(*[c.byref(x) for x in sizes])==0
            assert sizes[2].value==frames,(sizes[2].value,frames)
            assert call(device,13,P)(c.byref(rate))==0 and rate.value==hz,rate.value
            assert call(device,19,P,I,I,P)(lanes,2,frames,callbacks)==0
            assert call(device,7)()==0
            until=time.monotonic()+4
            while (len(messages)<len(expected[i]) or len(received)<=i) and time.monotonic()<until:
                time.sleep(.002)
            assert call(device,8)()==0
            assert call(device,20)()==0
            assert messages==expected[i],messages
            assert received==[1.]*(i+1),received
        assert rates==[44100,48000],rates
        assert sizes_seen==[512,128],sizes_seen
        assert call(device,2)()==0
        assert call(factory,2)()==0
        sys.exit(0)
    if sys.argv[1]=='negotiate':
        import faulthandler
        faulthandler.dump_traceback_later(6,exit=True)
        sizes=[I() for _ in range(4)]
        assert call(device,11,P,P,P,P)(*[c.byref(x) for x in sizes])==0
        assert [x.value for x in sizes]==[32,1024,256,-1]
        assert call(device,12,c.c_double)(96000)==-995
        assert call(device,12,c.c_double)(44100)==0
        assert call(device,14,c.c_double)(44100)==0
        rate=c.c_double()
        assert call(device,13,P)(c.byref(rate))==0 and rate.value==44100
        assert call(device,19,P,I,I,P)(lanes,2,123,callbacks)!=0
        assert call(device,19,P,I,I,P)(lanes,2,512,callbacks)==0
        assert call(device,14,c.c_double)(48000)!=0
        assert call(device,20)()==0
        assert call(device,19,P,I,I,P)(lanes,2,16,callbacks)!=0
        assert call(device,19,P,I,I,P)(lanes,2,32,callbacks)==0
        assert call(device,11,P,P,P,P)(*[c.byref(x) for x in sizes])==0
        assert sizes[2].value==32
        assert call(device,20)()==0
        assert call(device,2)()==0
        assert call(factory,2)()==0
        sys.exit(0)
    assert call(device,19,P,I,I,P)(lanes,2,256,callbacks)==0
    assert call(device,7)()==0
    until=time.monotonic()+5
    while (len(received)<3 or len(messages)<4) and time.monotonic()<until:time.sleep(.005)
    assert call(device,8)()==0
    assert call(device,20)()==0
    assert received==[1.,0.,1.],received
    assert released_after_close==[True]
    assert messages==[6,5,3,3],messages
    assert updates==[(0,23,41)],updates
    assert call(device,2)()==0
elif sys.argv[1] in ('yes','looper'):
    assert rc==0 and device,rc
    assert call(device,3,P)(None)==1
    a,b=I(),I()
    assert call(device,9,P,P)(c.byref(a),c.byref(b))==0 and a.value==b.value==32
    if sys.argv[1]=='looper':
        class Buffer(c.Structure):
            _fields_=[('input',I),('index',I),('halves',P*2)]
        lanes=(Buffer*3)(Buffer(1,10),Buffer(0,1),Buffer(0,7))
        received=[]
        @c.WINFUNCTYPE(None,I,I)
        def process(half,direct):
            src,send,echo=[c.c_double.from_address(l.halves[half]) for l in lanes]
            send.value=0.25 if not received else 0
            echo.value=src.value
            received.append(src.value)
        callbacks=(P*4)(c.cast(process,P),None,None,None)
        assert call(device,19,P,I,I,P)(lanes,3,256,callbacks)==0
        assert call(device,7)()==0
        import time
        until=time.monotonic()+5
        while len(received)<3 and time.monotonic()<until:
            time.sleep(.005)
        assert call(device,8)()==0
        assert call(device,20)()==0
        assert received==[0.,0.75,0.],received
    assert call(device,2)()==0
else:
    # An uninvited DAW may enumerate our driver. Only init opens the UI.
    assert rc==0 and device
    name=c.create_string_buffer(32)
    call(device,4,P)(name)
    assert name.value==b'ASIO Link Pro X'
    assert call(device,2)()==0
assert call(factory,2)()==0 and dll.DllCanUnloadNow()==0
