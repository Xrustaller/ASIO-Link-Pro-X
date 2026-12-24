"""Run clients in independent Python processes. Never touch a physical device."""
import os
import ctypes as c
from pathlib import Path
import struct
import subprocess
import sys

P,I,U,D=c.c_void_p,c.c_int32,c.c_uint32,c.c_double
A=c.POINTER(D)
Render=c.WINFUNCTYPE(None,P,c.c_uint64,I,I,c.c_uint64,A,A,c.c_size_t)
def client():
    dll=c.WinDLL(str(Path(os.environ.get('CARGO_TARGET_DIR',Path(__file__).resolve().parents[1]/'target'))/'release/asio_link_driver.dll'))
    connect=dll.AsioLinkOpenPeer
    connect.argtypes=[P,U,U,D,P,c.c_size_t,c.POINTER(P)]
    step=dll.AsioLinkProcessPeer
    step.argtypes=[P,Render,P]
    close=dll.AsioLinkClosePeer
    close.argtypes=[P]
    key=bytes.fromhex(sys.argv[1])
    role=sys.argv[2]
    profile=bytearray([255])*165320
    for i in range(5):struct.pack_into('<4I',profile,i*33064,0x404a7f,33064,i+1,256)
    # Physical channel 2 via group 1 uses the cell gain without master gain.
    struct.pack_into('<i',profile,12,0)
    struct.pack_into('<i',profile,16+4*(64+3),128 if role=='half' else 256)
    if role=='wdm':
        for k,col in [(0,2),(1,0)]:
            struct.pack_into('<i',profile,2*33064+16+4*(4096*k+31*64+col),64)
        struct.pack_into('<i',profile,33064+16+4*(31*64+2),256)
    if role=='half':return asio_client(dll,key,bytes(profile))
    ctx=P()
    for rate in [44100,48000]:
        rc=connect(key,32,4,rate,bytes(profile),len(profile),c.byref(ctx))
        assert rc==(-998 if rate==44100 else 0),rc
    other=P()
    assert connect(key,32,4,48000,bytes(profile),len(profile),c.byref(other))==-997 and not other
    assert dll.DllCanUnloadNow()==1
    seen=[]
    @Render
    def render(user,seq,h,direct,stamp,src,dst,n):
        seen.append((seq,h,direct,n,list(src[12:16]),list(src[8:12])))
        if role=='late':
            print('waiting',flush=True)
            sys.stdin.readline()
        for i in range(4):dst[i]=src[(8 if role=='wdm' else 12)+i]
        # Keep a quieter sample so clipping cannot hide a missing peer.
        if role=='wdm':dst[1]=dst[0]*.25
        else:dst[2+h]*=.25
    print('ready',flush=True)
    for i in range(1 if role=='late' else 2):
        for _ in range(10):
            rc=step(ctx,render,None)
            if rc!=1:break
        assert rc==0,(rc,role)
    if role!='late':
        scale=.5 if role=='half' else 1.
        assert seen==[(1,0,1,128,[scale,0,-scale,0],[1.,0,0,0] if role=='wdm' else [0]*4),
                      (2,1,0,128,[0,-scale,0,scale],[1.,0,0,0] if role=='wdm' else [0]*4)],seen
    print('done',flush=True)
    if role=='full':
        assert step(ctx,render,None)==-997
    assert close(ctx)==0 and dll.DllCanUnloadNow()==0

def asio_client(dll,key,profile):
    import threading
    factory=dll.AsioLinkCreateMultiClient
    factory.argtypes=[P,U,U,D,P,c.c_size_t,c.POINTER(P)]
    ctx=P()
    assert factory(key,32,4,48000,profile,len(profile),c.byref(ctx))==0
    table=c.cast(ctx,c.POINTER(c.POINTER(P)))[0]
    def method(i,*args):
        f=c.WINFUNCTYPE(I,P,*args)(table[i])
        return lambda *v:f(ctx,*v)
    class Buffer(c.Structure):
        _fields_=[('direction',I),('index',I),('halves',P*2)]
    buffers=(Buffer*2)(Buffer(1,3),Buffer(0,0))
    assert method(3,P)(None)==1
    a,b,d,e=I(),I(),I(),I()
    assert method(9,P,P)(c.byref(a),c.byref(b))==0 and a.value==b.value==32
    assert method(10,P,P)(c.byref(a),c.byref(b))==0 and (a.value,b.value)==(23,41)
    assert method(11,P,P,P,P)(*map(c.byref,[a,b,d,e]))==0 and [x.value for x in [a,b,d,e]]==[4,4,4,-1]
    assert method(12,D)(44100)==-995 and method(14,D)(48000)==0
    info=(I*13)(3,1)
    assert method(18,P)(info)==0 and info[4]==20
    seen=[]
    done=threading.Event()
    @c.WINFUNCTYPE(P,P,I,I)
    def switch(time,h,direct):
        src=(D*4).from_address(buffers[0].halves[h])
        dst=(D*4).from_address(buffers[1].halves[h])
        dst[:]=src[:]
        dst[2+h]*=.25
        n,t=(U*2)(),(U*2)()
        rc=method(17,P,P)(n,t)
        seen.append((h,direct,list(src),rc,list(n),list(t),list((U*10).from_address(time))[6:10]))
        if len(seen)==2:done.set()
        return time
    cb=(P*4)(None,None,None,c.cast(switch,P))
    create=method(19,P,I,I,P)
    assert create(buffers,2,8,cb)==-998
    assert create(buffers,2,4,cb)==0
    assert method(18,P)(info)==0 and info[2]==1
    assert method(7)()==0
    print('ready',flush=True)
    assert done.wait(timeout=5)
    assert seen[0][:5]==(0,1,[.5,0,-.5,0],0,[0,0]),seen
    assert seen[1]==(1,0,[0,-.5,0,.5],0,[2,4],[3,456],[3,456,2,4]),seen
    print('done',flush=True)
    assert method(8)()==0 and method(20)()==0
    assert method(18,P)(info)==0 and info[2]==0
    assert method(2)()==0 and dll.DllCanUnloadNow()==0

def check(dll,obj,call,backend,outputs,wdm=False):
    add=dll.AsioLinkAddPeer
    add.argtypes=[P,U,P]
    remove=dll.AsioLinkRemovePeer
    remove.argtypes=[P,P]
    workers=[]
    try:
        for role in (['wdm'] if wdm else ['full','half','late']):
            key=(c.c_ubyte*16)()
            assert add(obj,0 if role=='late' else 1000,key)==0
            p=subprocess.Popen([sys.executable,'-B',__file__,bytes(key).hex(),role],stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True,creationflags=subprocess.CREATE_NO_WINDOW)
            workers.append((key,p,role))
            assert p.stdout.readline().strip()=='ready',role
        assert call(7)()==0
        if wdm:
            assert list(outputs[0])==[1.,0.,.25,-.25],list(outputs[0])
        else:
            assert list(outputs[0])==[1.,-.25,-.625,-.25],list(outputs[0])
            assert list(outputs[1])==[.25,-1.,.25,.625],list(outputs[1])
        for key,p,role in workers:
            if role=='late':
                assert p.stdout.readline().strip()=='waiting'
                p.stdin.write('resume\n');p.stdin.flush()
            assert p.stdout.readline().strip()=='done',role
            if role!='late':
                assert remove(obj,key)==0
                assert remove(obj,key)==-998
            assert p.wait(timeout=5)==0
        if not wdm:
            backend[0](0,1)
            assert list(outputs[0])==[.75,-.25,-.25,-.25]
            assert remove(obj,workers[-1][0])==0
        assert call(8)()==0
        print('PASS: independent Rust DLL peers, '+('shared WDM input and capture' if wdm else 'two returns, both halves, late block discarded, disconnect'))
    finally:
        for key,p,role in workers:
            if p.poll() is None:p.kill();p.wait()
            p.stdin.close();p.stdout.close()
if __name__=='__main__':client()
