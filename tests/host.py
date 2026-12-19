"""Load only our private release DLL. No registry access, audio or ASIO discovery."""
import os
import ctypes as c, uuid, threading, time
from pathlib import Path
P,I,U,D=c.c_void_p,c.c_int32,c.c_uint32,c.c_double
def guid(v):return (c.c_uint8*16).from_buffer_copy(uuid.UUID(v).bytes_le)
cls=guid('67472d87-a356-4a76-9f4f-2397b0659d52')
factory_iid=guid('00000001-0000-0000-c000-000000000046')
unknown=guid('00000000-0000-0000-c000-000000000046')
dll=c.WinDLL(str(Path(os.environ.get('CARGO_TARGET_DIR',Path(__file__).resolve().parents[1]/'target'))/'release/asio_link_driver.dll'))
dll.DllGetClassObject.argtypes=[P,P,P]
def method(obj,index,*params,ret=I):
    table=c.cast(obj,c.POINTER(c.POINTER(P)))[0]
    f=c.WINFUNCTYPE(ret,P,*params)(table[index])
    return lambda *args:f(obj,*args)
assert dll.DllCanUnloadNow()==0
factory=P()
assert dll.DllGetClassObject(unknown,factory_iid,c.byref(factory))<0
assert dll.DllGetClassObject(cls,factory_iid,c.byref(factory))==0
assert dll.DllCanUnloadNow()==1
dev=P()
assert method(factory,3,P,P,P)(None,cls,c.byref(dev))==0
assert method(factory,2)()==0
def call(i,*params,ret=I):return method(dev,i,*params,ret=ret)
q=P()
assert call(0,P,P)(unknown,c.byref(q))==0 and q.value==dev.value
assert call(1)()==3 and call(2)()==2 and call(2)()==1
assert call(7)()==-997
buf=c.create_string_buffer(124)
call(6,P,ret=None)(buf)
assert buf.value==b'No buffers created'
call(6,P,ret=None)(buf)
assert buf.value==b''
assert call(3,P)(None)==1
call(4,P,ret=None)(buf)
assert buf.value==b'ASIO Link Null Driver' and call(5)()==2
a,b=I(1),I(1)
assert call(9,P,P)(c.byref(a),c.byref(b))==0 and (a.value,b.value)==(0,0)
assert call(12,D)(12345)==-995
rate=D()
assert call(13,P)(c.byref(rate))==0 and rate.value==44100
assert call(14,D)(48000)==0
sizes=[I() for _ in range(4)]
assert call(11,P,P,P,P)(*map(c.byref,sizes))==0
assert [x.value for x in sizes]==[48,960,480,8]
count=I(1)
assert call(15,P,P)(buf,c.byref(count))==0 and buf.raw[16:].startswith(b'ASIOLink Clock\0')
assert call(16,I)(1)==-998 and call(16,I)(0)==0
assert call(18,P)(buf)==0 and call(21)()==0 and call(22,I,P)(0,None)==-998 and call(23)()==0
done=threading.Event()
events=[]
@c.WINFUNCTYPE(P,P,I,I)
def callback(t,idx,direct):
    sample,clock=(U*2)(),(U*2)()
    result=call(17,P,P)(sample,clock)
    events.append((result,t,idx,direct,sample[0],sample[1],clock[0]<<32|clock[1]))
    if len(events)>=4:done.set()
callbacks=(P*4)(None,None,None,c.cast(callback,P))
for _ in range(3):
    done.clear()
    events.clear()
    create=call(19,P,I,I,P)
    assert create(None,0,480,callbacks)==0
    assert create(None,0,480,callbacks)==-997
    assert call(10,P,P)(c.byref(a),c.byref(b))==0 and (a.value,b.value)==(480,480)
    assert call(7)()==0 and call(7)()==0
    assert done.wait(3)
    assert call(8)()==0
    n=len(events)
    time.sleep(.025)
    assert len(events)==n
    for i,e in enumerate(events):
        assert e[:6]==(0,None,i%2,1,0,i*480),e
    assert call(20)()==0
assert call(2)()==0 and dll.DllCanUnloadNow()==0
print("PASS: 24 slots, 3 timer cycles, callback positions, unload")
