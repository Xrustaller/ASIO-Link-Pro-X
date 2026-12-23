"""Run an application and a synthetic IASIO device on opposite sides of the Rust DLL."""
import ctypes as c
import struct
from pathlib import Path
from host import dll,method,P,I,D,U
class Buffer(c.Structure):
    _fields_=[('input',I),('index',I),('halves',P*2)]
class Info(c.Structure):
    _fields_=[('index',I),('input',I),('active',I),('group',I),('kind',I),('name',c.c_char*32)]
assert c.sizeof(Buffer)==24 and c.sizeof(Info)==52
vt=(P*24)()
device=c.pointer(c.cast(vt,P))
keep=[]
def slot(i,*params,ret=I):
    def register(f):
        cb=c.WINFUNCTYPE(ret,P,*params)(f)
        keep.append(cb)
        vt[i]=c.cast(cb,P)
        return cb
    return register
refs=1
events=[]
@slot(1,ret=U)
def add(p):
    global refs
    refs+=1
    return refs
@slot(2,ret=U)
def release(p):
    global refs
    refs-=1
    return refs
@slot(3,P)
def init(p,w):
    events.append('init')
    return 1
@slot(5)
def version(p):return 1
@slot(9,c.POINTER(I),c.POINTER(I))
def channels(p,a,b):
    a[0],b[0]=2,1
    return 0
@slot(10,c.POINTER(I),c.POINTER(I))
def latency(p,a,b):
    a[0],b[0]=23,41
    return 0
@slot(13,c.POINTER(D))
def rate(p,hz):
    hz[0]=48000
    return 0
output_kind=19
@slot(18,c.POINTER(Info))
def info(p,o):
    o[0].kind=16 if o[0].input else output_kind
    o[0].name=b'Synthetic'
    return 0
@slot(17,c.POINTER(U),c.POINTER(U))
def position(p,s,t):
    s[0],s[1]=0,42
    t[0],t[1]=0,500000
    return 0
inp=[(c.c_int16*4)(32767,0,-32767,0),(c.c_int16*4)(0,-32767,0,32767)]
out=[(c.c_float*4)(9,9,9,9) for _ in range(2)]
plain=c.WINFUNCTYPE(None,I,I)
timed=c.WINFUNCTYPE(P,P,I,I)
msg=c.WINFUNCTYPE(I,I,I,P,c.POINTER(D))
rate_change=c.WINFUNCTYPE(None,D)
notifications=[]
@msg
def handle(selector,value,ptr,opt):
    notifications.append((selector,value))
    return 1 if selector==7 else 0
@rate_change
def on_rate(hz):
    notifications.append(hz)
backend=None
time_info=(U*40)()
time_info[6:10]=[3,456,2,4]
time_info[12]=3  # kSystemTimeValid | kSamplePositionValid
time_ptr=c.addressof(time_info)
fail=False
@slot(19,c.POINTER(Buffer),I,I,c.POINTER(P))
def create(p,d,n,frames,cb):
    global backend
    events.append([(d[i].input,d[i].index) for i in range(n)])
    if fail or frames!=4 or n!=2:return -997
    for i in range(n):
        for h in range(2):
            d[i].halves[h]=c.addressof((inp if d[i].input else out)[h])
    notify=msg(cb[2])
    notifications.clear()
    result=notify(7,0,None,None)
    rate_change(cb[1])(48000)
    if result!=1 or notifications!=[(7,0),(8,0),48000.]:return -999
    backend=(plain(cb[0]),timed(cb[3]))
    return 0
@slot(7)
def start(p):
    events.append('start')
    backend[0](0,1)
    backend[1](time_ptr,1,0)
    return 0
@slot(8)
def stop(p):
    events.append('stop')
    return 0
@slot(20)
def dispose(p):
    global backend
    events.append('dispose')
    backend=None
    return 0
profile=bytearray([255])*165320
for i in range(5):struct.pack_into('<4I',profile,i*33064,0x404a7f,33064,i+1,256)
# Physical input 2 -> virtual input 4, plus a direct send to physical output 1.
struct.pack_into('<i',profile,16+4*(64+3),256)
struct.pack_into('<i',profile,16+4*(4096+64),128)
wrap=dll.AsioLinkCreateHosted
wrap.argtypes=[P,P,c.c_size_t,I,c.POINTER(P)]
obj=P()
assert wrap(device,bytes(profile),len(profile)-1,32,c.byref(obj))==-998 and not obj.value
create_session=dll.AsioLinkCreateSession
create_session.argtypes=[P,c.c_size_t,P,U,P,c.POINTER(P)]
header=b'ALPX64\x01\0aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee'+struct.pack('<I',32)
session=header+profile
for bad in (session[:-1], header+bytes(len(profile)),header[:44]+bytes(4)+profile):
    assert create_session(bad,len(bad),device,0,None,c.byref(obj))<0 and not obj.value and refs==1
assert create_session(session,len(session),device,0,None,c.byref(obj))==0
assert refs==2 and dll.DllCanUnloadNow()==1
def call(i,*params):return method(obj,i,*params)
assert call(3,P)(None)==1 and call(5)()==2
a,b=I(),I()
assert call(9,P,P)(c.byref(a),c.byref(b))==0 and a.value==b.value==32
for ch,direction,kind,name in [(3,1,16,b'LinkIn4'),(1,1,16,b'Synthetic'),(4,0,19,b'LinkOut5')]:
    desc=Info(ch,direction)
    assert call(18,P)(c.byref(desc))==0 and (desc.kind,desc.name)==(kind,name)
buffers=(Buffer*3)(Buffer(1,3),Buffer(0,0),Buffer(1,1))
import threading
update=dll.AsioLinkUpdateProfile
update.argtypes=[P,P,c.c_size_t]
def apply_profile(data):return update(obj,bytes(data),len(data))
busy_results=[]
probe=None
seen=[]
def process(t,index,direct):
    if probe is not None:
        worker=threading.Thread(target=lambda:busy_results.append(apply_profile(probe)))
        worker.start()
        worker.join(timeout=2)
        busy_results.append(worker.is_alive())
    sample=(U*2)()
    clock=(U*2)()
    rc=call(17,P,P)(sample,clock)
    source=(c.c_int16*4).from_address(buffers[0].halves[index])
    kind=c.c_float if output_kind==19 else c.c_int16
    target=(kind*4).from_address(buffers[1].halves[index])
    seen.append((t,index,direct,rc,sample[1],list(source)))
    target[:]=[.25,-.25,.25,-.25] if output_kind==19 else [8192,-8192,8192,-8192]
@plain
def basic(index,direct):process(0,index,direct)
@timed
def extended(t,index,direct):
    process(t,index,direct)
    return t
callbacks=(P*4)(c.cast(basic,P),c.cast(on_rate,P),c.cast(handle,P),c.cast(extended,P))
make=call(19,P,I,I,P)
fail=True
assert make(buffers,3,4,callbacks)==-997 and refs==2
assert not any(buf.halves[0] for buf in buffers)
fail=False
for _ in range(2):
    seen.clear()
    assert make(buffers,3,4,callbacks)==0
    assert events[-1]==[(0,0),(1,1)] and refs==3
    assert make(buffers,3,4,callbacks)==-997
    assert call(7)()==0
    assert seen==[(0,0,1,0,42,list(inp[0])),(time_ptr,1,0,0,42,list(inp[1]))],seen
    assert list(out[0])==[.75,-.25,-.25,-.25],list(out[0])
    assert list(out[1])==[.25,-.75,.25,.25],list(out[1])
    changed=bytearray(profile)
    struct.pack_into('<i',changed,16+4*(64+3),-1)
    struct.pack_into('<i',changed,16+4*(4096+64),256)
    probe=changed
    backend[0](0,1)
    probe=None
    assert busy_results==[-997,False],busy_results
    busy_results.clear()
    assert seen[-1][-1]==list(inp[0])
    assert apply_profile(changed)==0
    assert apply_profile(bytes(len(profile)))==-998
    backend[1](time_ptr,1,1)
    assert seen[-1][-1]==[0]*4
    assert list(out[1])==[.25,-1.25,.25,.75],list(out[1])
    assert apply_profile(profile)==0
    backend[0](0,1)
    assert seen[-1][-1]==list(inp[0]) and list(out[0])==[.75,-.25,-.25,-.25]
    assert call(8)()==0 and call(20)()==0
    assert events[-3:]==['start','stop','dispose'] and refs==2
from peers import check as check_peers
assert make(buffers,3,4,callbacks)==0
check_peers(dll,obj,call,backend,out)
assert call(20)()==0
assert call(2)()==0 and refs==1
assert dll.DllCanUnloadNow()==0
print('PASS: hosted DLL, sparse requests, virtual channels, double buffers, OAS, callback return mix, retry and release')

# Reuse the same mock driver and application with WDM active. No device I/O.
transfer=c.WINFUNCTYPE(I,P,c.c_size_t)
transport=dll.AsioLinkCreateWithTransport
transport.argtypes=[P,P,c.c_size_t,I,U,transfer,c.POINTER(P)]
profile[16:16+32768]=b'\xff'*32768
for i in range(5):profile[33064*i+0x80a8:33064*(i+1)]=bytes(128)
def route(g,bank,row,col,value=256):
    struct.pack_into('<i',profile,(g-1)*33064+16+4*(bank*4096+64*row+col),value)
packets=[]
peer_capture=[]
fault=None
@transfer
def send(ptr,n):
    if n!=0x54c+32*4*4:
        packets.append(('bad length',n))
        return -1
    buf=(c.c_ubyte*n).from_address(ptr)
    frames,size,flag,mode,direction,stamp,hz=struct.unpack_from('<5IQI',buf)
    offset=struct.unpack_from('<i',buf,32+4*idx)[0]
    start=0x54c+idx*per*4*4
    if direction==2:
        packets.append(('read',offset,hz,frames,size))
        if fault=='missing':return -1
        if fault=='short':return 20
        struct.pack_into('<i',buf,0x188+4*idx,1)
        for loc,active in [(0x24c,0x48c),(0x36c,0x4cc)]:
            struct.pack_into('<i',buf,active+idx*4,1)
            struct.pack_into('<HHIIHHH',buf,loc+18*idx,1,per,44100 if fault=='rate' else hz,hz*per*2,per*2,16,0)
        if fault!='idle':struct.pack_into('<h',buf,start+2,32767)
    else:
        samples=[struct.unpack_from('<h',buf,start+i*per*2)[0] for i in range(4)]
        peer_capture.append(struct.unpack_from('<h',buf,start+2)[0])
        packets.append(('write',offset,samples))
    return 0x3c4
for devices in (16,4):
    per=32//devices
    idx=devices-1
    # WDM last stereo/device channel -> host input 4, driver out 1, WDM capture.
    for group in (2,3):
        base=(group-1)*33064
        profile[base+16:base+16+32768]=b'\xff'*32768
        struct.pack_into('<d',profile,base+0x80a8+8*idx,25.)
    route(2,0,idx*per+1,3)
    route(2,1,idx*per+1,0,128)
    route(3,1,idx*per,0)
    route(3,0,idx*per,3)
    assert transport(device,bytes(profile),len(profile),32,devices,send,c.byref(obj))==0
    assert call(3,P)(None)==1
    assert call(19,P,I,I,P)(buffers,3,4,callbacks)==0
    if devices==16:
        check_peers(dll,obj,call,backend,out,wdm=True)
        assert peer_capture==[16383,16383],peer_capture
        peer_capture.clear()
    for fault in ('idle',None,'missing','short','rate',None):
        packets.clear()
        seen.clear()
        assert call(7)()==0 and call(8)()==0
        assert not any(peer_capture)
        first=32767 if fault is None else 0
        assert [x[-1] for x in seen]==[[first,0,0,0]]*2,seen
        assert list(out[0])==[.75 if fault is None else .25,-.25,.25,-.25]
        r=('read',-1200,48000,4,512)
        if fault in ('missing','short'):assert packets==[r,r],packets
        else:
            samples=[32767 if fault is None else 8191,-8191,8191,-8191] if fault!='rate' else [0]*4
            assert packets==[r,('write',1200,samples)]*2,packets
    assert call(7)()==0
    old_buffers=[list(b.halves) for b in buffers]
    # Hardware wiring is downstream of both MIX taps. Explicit silence must
    # survive malformed updates and switching back to a legacy profile.
    hardware=bytearray(33064)
    struct.pack_into('<4I',hardware,0,0x404a7f,33064,10,256)
    hardware[16:0x8010]=b'\xff'*32768
    hardware[0x8010:0x8018]=b'ALPXOUT1'
    assert apply_profile(profile+hardware)==0
    assert apply_profile(profile+hardware[:-1])==-998
    packets.clear()
    backend[0](0,1)
    assert list(out[0])==[0]*4 and packets==[r,('write',1200,samples)]
    struct.pack_into('<i',hardware,16+4*4096,128)
    assert apply_profile(profile+hardware)==0
    packets.clear()
    backend[0](1,1)
    assert list(out[1])==[.375,-.125,.125,-.125] and packets==[r,('write',1200,samples)]
    assert apply_profile(profile)==0
    backend[0](0,1)
    assert list(out[0])==[.75,-.25,.25,-.25]
    # Delay-only updates must preserve live routes, both buffer halves and PCM.
    delays=bytearray(profile)
    struct.pack_into('<d',delays,33064+0x80a8+8*idx,-2.5)
    struct.pack_into('<d',delays,2*33064+0x80a8+8*idx,7.25)
    probe=delays
    backend[0](0,1)
    probe=None
    assert busy_results==[-997,False],busy_results
    busy_results.clear()
    invalid=bytearray(delays)
    struct.pack_into('<d',invalid,2*33064+0x80a8+8*idx,float('nan'))
    assert apply_profile(invalid)==-998
    packets.clear()
    backend[0](0,1)
    assert packets==[r,('write',1200,samples)],packets
    assert apply_profile(delays)==0
    assert apply_profile(invalid)==-998
    for half in (1,0):
        packets.clear()
        backend[0](half,1)
        assert packets==[('read',120,48000,4,512),('write',348,samples)],packets
        assert seen[-1][-1]==[32767,0,0,0] and list(out[half])==[.75,-.25,.25,-.25]
    assert apply_profile(profile)==0
    changed=bytearray(profile)
    struct.pack_into('<i',changed,33064+12,0)
    struct.pack_into('<i',changed,2*33064+12,0)
    for group,delay in [(2,10.),(3,5.)]:
        struct.pack_into('<d',changed,(group-1)*33064+0x80a8+8*idx,delay)
    invalid=bytearray(changed)
    struct.pack_into('<d',invalid,2*33064+0x80a8+8*idx,float('nan'))
    assert apply_profile(invalid)==-998
    packets.clear()
    backend[0](0,1)
    assert seen[-1][-1]==[32767,0,0,0] and packets==[r,('write',1200,samples)]
    assert apply_profile(changed)==0
    for half in (1,0):
        packets.clear()
        backend[0](half,1)
        assert packets==[('read',-480,48000,4,512),('write',240,[0]*4)],packets
        assert seen[-1][-1]==[0]*4 and list(out[half])==[.25,-.25,.25,-.25]
    assert old_buffers==[list(b.halves) for b in buffers] and events[-1]=='start'
    assert call(8)()==0 and call(20)()==0
    assert call(19,P,I,I,P)(buffers,3,4,callbacks)==0
    packets.clear()
    assert call(7)()==0
    assert packets==[('read',-480,48000,4,512),('write',240,[0]*4)]*2
    assert apply_profile(profile)==0
    packets.clear()
    backend[0](0,1)
    assert packets==[r,('write',1200,samples)]
    assert call(8)()==0
    assert call(20)()==0 and call(2)()==0 and refs==1
assert dll.DllCanUnloadNow()==0
# Sum microphone, Windows audio and DAW return at an integer hardware output.
output_kind=16
float_out=out
out=[(c.c_int16*4)() for _ in range(2)]
route(1,1,1,0)
assert transport(device,bytes(profile),len(profile),32,devices,send,c.byref(obj))==0
assert call(3,P)(None)==1 and call(19,P,I,I,P)(buffers,3,4,callbacks)==0
assert call(7)()==0
assert list(out[0])==[32767,-8192,-24575,-8192],list(out[0])
assert list(out[1])==[24575,-32767,8192,24575],list(out[1])
assert call(8)()==0 and call(20)()==0 and call(2)()==0 and refs==1
out=float_out
output_kind=19
print('PASS: integer device overload with microphone, WDM and DAW')
print('PASS: injected WDM 16x2 and 4x8, idle to impulse, matrix routing, clipping, timing offsets, failed/short transfers, recovery')

print("PASS: live ASIO/WDM profile replacement, busy, rollback, persistence and buffer identity")
# Optional read-only check for the user's 32-channel 16x2 unity-gain profiles.
# Time slots 0..31 identify ASIO inputs, 32..63 speakers, 64..95 DAW returns.
import sys
def verify_profile(path,edited=None):
    global obj,backend
    raw=Path(path).read_bytes()
    session_file=raw.startswith(b'ALPX64')
    data=raw[48:] if session_file else raw
    assert len(data) in (165320,198384)
    extended_outputs=len(data)>165320
    expected_host=[set() for _ in range(32)]
    expected_out=[{64+i} for i in range(32)]
    expected_capture=[set() for _ in range(32)]
    expected_device=[set(),set()] if extended_outputs else expected_out[:2]
    links=[]
    for base in range(0,len(data),33064):
        magic,size,g,master=struct.unpack_from('<4I',data,base)
        assert magic==0x404a7f and size==33064 and master==256
        for i,(level,) in enumerate(struct.iter_unpack('<i',data[base+16:base+32784])):
            if level<0:continue
            bank,row,col=i//4096,(i//64)%64,i%64
            if g==10 and (row>=2 or col>=32):continue
            assert row<32 and col<32 and level==256 and g in (1,2,3,10)
            links.append((g,bank,row,col))
            if g in (1,2):
                assert g==2 or row<2
                (expected_host,expected_out)[bank][col].add((g-1)*32+row)
    for g,bank,row,col in links:
        if g==3:expected_capture[row].update((expected_host,expected_out)[bank][col])
        if g==10:expected_device[row].update((expected_host,expected_out)[bank][col])
    frames=256
    block=c.c_int16*frames
    physical=[[block(),block()] for _ in range(4)]
    for i in range(2):
        for h in range(2):physical[i][h][i]=32767
    @slot(9,c.POINTER(I),c.POINTER(I))
    def two(p,a,b):
        a[0],b[0]=2,2
        return 0
    @slot(18,c.POINTER(Info))
    def describe(p,o):
        o[0].kind=16
        return 0
    @slot(19,c.POINTER(Buffer),I,I,c.POINTER(P))
    def allocate(p,d,n,f,cb):
        global backend
        if n!=4 or f!=frames:return -997
        for i in range(n):
            lane=d[i].index+(0 if d[i].input else 2)
            for h in range(2):d[i].halves[h]=c.addressof(physical[lane][h])
        backend=plain(cb[0]),timed(cb[3])
        return 0
    actual_capture=[]
    def positions(samples):
        return {(i,x) for i,x in enumerate(samples) if x!=0}
    def pulses(times):
        return {(i,32767) for i in times}
    @transfer
    def io(ptr,n):
        if n!=0x54c+32*frames*4:return -1
        buf=(c.c_ubyte*n).from_address(ptr)
        read=struct.unpack_from('<I',buf,16)[0]==2
        if read:
            for i in range(16):
                struct.pack_into('<i',buf,0x188+4*i,1)
                for loc,active in [(0x24c,0x48c),(0x36c,0x4cc)]:
                    struct.pack_into('<i',buf,active+4*i,1)
                    struct.pack_into('<HHIIHHH',buf,loc+18*i,1,2,48000,192000,4,16,0)
            for ch in range(32):
                offset=0x54c+ch//2*frames*8+2*(ch%2)
                struct.pack_into('<h',buf,offset+4*(32+ch),32767)
        else:
            actual_capture.append([positions((c.c_int16*(frames*2)).from_address(ptr+0x54c+ch//2*frames*8)[ch%2::2]) for ch in range(32)])
        return 0x3c4
    descriptors=(Buffer*64)(*[Buffer(direction,i) for direction in (1,0) for i in range(32)])
    host_blocks=[]
    @plain
    def render(h,direct):
        host_blocks.append([positions(block.from_address(descriptors[i].halves[h])) for i in range(32)])
        for i in range(32):block.from_address(descriptors[32+i].halves[h])[64+i]=32767
    cb=(P*4)(c.cast(render,P),None,None,None)
    if session_file:
        assert create_session(raw,len(raw),device,16,io,c.byref(obj))==0
    else:
        assert transport(device,data,len(data),32,16,io,c.byref(obj))==0
    assert call(3,P)(None)==1
    assert call(19,P,I,I,P)(descriptors,64,frames,cb)==0
    assert call(7)()==0
    assert len(host_blocks)==len(actual_capture)==2
    def verify_block(index,h):
        for i in range(32):
            assert host_blocks[index][i]==pulses(expected_host[i]),('host',h,i,host_blocks[index][i],expected_host[i])
            assert actual_capture[index][i]==pulses(expected_capture[i]),('capture',h,i,actual_capture[index][i],expected_capture[i])
        for i in range(2):
            assert positions(physical[2+i][h])==pulses(expected_device[i]),('output',h,i)
    for h in (0,1):verify_block(h,h)
    muted=bytearray(data)
    for base in range(0,len(data),33064):
        if struct.unpack_from('<I',data,base+8)[0] in (1,2,3):
            struct.pack_into('<i',muted,base+12,0)
    if edited:
        from_panel=Path(edited).read_bytes()
        assert from_panel==muted
        muted=from_panel
    assert apply_profile(muted)==0
    for h in (0,1):
        backend[0](h,1)
        assert not any(host_blocks[-1]) and not any(actual_capture[-1])
        for i in range(2):
            assert positions(physical[2+i][h])==pulses(t for t in expected_device[i] if t>=64)
    assert apply_profile(data)==0
    for h in (0,1):
        backend[0](h,1)
        verify_block(-1,h)
    assert call(8)()==0 and call(20)()==0 and call(2)()==0 and refs==1
    print('PASS:',Path(path).name,len(links),'routes, both halves, all 32 input and capture channels, 2 physical outputs, live mute and restore')
if sys.argv[1:2]==['--panel-update']:
    verify_profile(sys.argv[2],sys.argv[3])
else:
    for filename in sys.argv[1:]:verify_profile(filename)
