"""Offline audio fixture and detector. No device discovery or playback."""
from pathlib import Path
import argparse
import numpy as np
import soundfile as sf

def fixture(rate):
    # Reproducible, uncorrelated 5 ms markers at -30 dBFS peak.
    size=rate//200
    rng=np.random.default_rng(411)
    markers=rng.uniform(-1.,1.,(50,size))
    markers*=np.hanning(size)[None,:]*.0316
    return markers

def detect(track,rate):
    ref=fixture(rate)
    size=ref.shape[1]
    audio=np.asarray(track,dtype=float)
    anchor=ref[-10:].reshape(-1)
    if len(audio)<len(anchor):
        raise ValueError("Recording too short")
    # Search for the last 50 ms first. Unknown leading capture silence is allowed.
    best=(0.,0)
    norm=np.linalg.norm(anchor)
    step=rate
    for start in range(0,len(audio)-len(anchor)+1,step):
        part=audio[start:start+step+len(anchor)-1]
        l=1<<(len(part)+len(anchor)-2).bit_length()
        cross=np.fft.irfft(np.fft.rfft(part,l)*np.fft.rfft(anchor[::-1],l),l)[len(anchor)-1:len(part)]
        power=np.r_[0.,np.cumsum(part*part)]
        scores=np.abs(cross)/(norm*np.sqrt(np.maximum(1e-16,power[len(anchor):]-power[:-len(anchor)])))
        k=int(np.argmax(scores))
        best=max(best,(scores[k],start+k))
    if best[0]<.65:
        raise ValueError("End marker not detected. Check rate, routing and recording level.")
    offset=best[1]-40*size
    if offset<0:
        raise ValueError("Capture started too late. Begin recording before playback.")
    got=audio[offset:offset+size*50].reshape(50,size)
    gain=(ref*got).sum(axis=1)/(ref*ref).sum(axis=1)
    corr=np.abs((ref*got).sum(axis=1))/np.maximum(np.linalg.norm(ref,axis=1)*np.linalg.norm(got,axis=1),1e-16)
    present=(corr>.65)&(np.abs(gain)>.1*np.median(np.abs(gain[-10:])))
    if not present.any():raise ValueError("No matching audio")
    return int(np.argmax(present)),''.join('+' if ok else '-' for ok in present)

def check():
    for rate in [44100,48000,96000]:
        ref=fixture(rate)
        for missing in [0,1,10,25,26]:
            data=ref.copy()
            data[:missing]=0
            result,marks=detect(np.r_[np.zeros(rate+77),data.ravel()*-.25,np.zeros(100)],rate)
            assert result==missing and marks=='-'*missing+'+'*(50-missing)
    try:detect(np.zeros(48000),48000)
    except ValueError:pass
    else:raise AssertionError
    print("PASS: 15 onset cases, three rates, silent recording rejected")

if __name__=="__main__":
    cmd=argparse.ArgumentParser()
    cmd.add_argument("--integration",action="store_true")
    cmd.add_argument("--make",type=Path)
    cmd.add_argument("--rate",type=int,choices=[44100,48000,96000],default=48000)
    cmd.add_argument("--check",type=Path)
    cmd.add_argument("--channel",type=int,default=1)
    args=cmd.parse_args()
    if args.integration:
        import os,subprocess,tempfile
        with tempfile.TemporaryDirectory() as tmp:
            root=Path(tmp)
            (fixture(48000).flatten()*32767).astype('<i2').tofile(root/'input.pcm')
            env=dict(os.environ,ASIO_ONSET_DIR=tmp)
            subprocess.run(['cargo','test','--offline','--locked','--release','-p','asio-desktop','-j','1','desktop_roundtrip'],env=env,check=True)
            data,rate=sf.read(root/'stall.flac',always_2d=True)
            assert rate==48000 and data.shape==(768,8)
            expected=np.zeros_like(data)
            for channel in range(3):
                expected[channel*256,channel]=1.
            np.testing.assert_allclose(data,expected,rtol=0,atol=2**-23)
            print("PASS: stalled ASIO, all three FLAC blocks decoded in order")
            slow,rate=sf.read(root/'slow.flac',always_2d=True)
            assert rate==48000
            np.testing.assert_allclose(slow,expected,rtol=0,atol=2**-23)
            print("PASS: delayed FLAC write and sync, exactly three blocks in order")
            for muted in [0,24]:
                data,rate=sf.read(root/f'capture-{muted}.flac',always_2d=True)
                count,marks=detect(data[:,0],rate)
                print('Model',muted*256,'muted frames:',marks,count*5,'ms')
                assert count==0 if muted==0 else count in (25,26)
    elif args.make:
        with args.make.open("xb") as f:
            sf.write(f,fixture(args.rate).reshape(-1),args.rate,format="WAV",subtype="PCM_16")
    elif args.check:
        with sf.SoundFile(args.check) as f:
            if f.samplerate not in [44100,48000,96000] or not 1<=args.channel<=f.channels:
                cmd.error("Select an existing channel and use a supported sampling rate")
            data=f.read(frames=f.samplerate*30,always_2d=True)[:,args.channel-1]
            blocks,marks=detect(data,f.samplerate)
            print(marks)
            print(f"Missing prefix estimate: {1000*(f.samplerate//200)*blocks/f.samplerate:.2f} ms (one marker ~5 ms)")
    else:check()
