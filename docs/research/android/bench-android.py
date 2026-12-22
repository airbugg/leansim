#!/usr/bin/env python3
"""Benchmark harness for the leansim_bench AVD only. Usage: bench.py STEP..."""
import json, os, re, shutil, subprocess as sp, sys, time
HOME=os.path.expanduser("~"); SDK=HOME+"/Library/Android/sdk"
ADB=SDK+"/platform-tools/adb"; EMU=SDK+"/emulator/emulator"
SLIM="/private/tmp/claude-501/s/924738417579/scratchpad/avdslim-src/bin/avdslim"
AVD="leansim_bench"; RAW=HOME+"/dev/simslim-research/android-bench-raw"
os.environ["ANDROID_HOME"]=SDK
SETTLE=int(os.environ.get("SETTLE","120"))
def sh(cmd,t=60):
    try:
        r=sp.run(cmd,stdout=sp.PIPE,stderr=sp.STDOUT,timeout=t); return r.stdout.decode(errors="replace")
    except sp.TimeoutExpired: return "TIMEOUT"
def adb(port,*a,t=30): return sh([ADB,"-s",f"emulator-{port}",*a],t)
def log(rec):
    with open(RAW+"/results.jsonl","a") as f: f.write(json.dumps(rec)+"\n")
    print(json.dumps({k:v for k,v in rec.items() if k not in("meminfo","raw")}),flush=True)
def host():
    mp=sh(["memory_pressure","-Q"]); free=re.search(r"free percentage: (\d+)",mp)
    vs=dict(re.findall(r'"?([A-Za-z -]+)"?:\s+(\d+)\.',sh(["vm_stat"])))
    pg=lambda k: round(int(vs.get(k,0))*16384/1048576)
    vm=dict(free=pg("Pages free"),file_backed=pg("File-backed pages"),anon=pg("Anonymous pages"),wired=pg("Pages wired down"),compressor=pg("Pages occupied by compressor"))
    return dict(vm_mb=vm,free_pct=int(free[1]) if free else None, swap=sh(["sysctl","-n","vm.swapusage"]).strip(),
      level=int(sh(["sysctl","-n","kern.memorystatus_vm_pressure_level"])), load=os.getloadavg()[0],
      disk_gb=round(shutil.disk_usage(HOME).free/1e9,1))
def guard(where):
    h=host(); log(dict(kind="host",where=where,t=time.strftime("%H:%M:%S"),**h))
    if h["level"]>=4 or h["disk_gb"]<12: raise RuntimeError(f"host too tight at {where}: {h}")
class Emu:
    def __init__(s,port,flags,tag):
        s.port,s.tag=port,tag; s.args=[EMU,"-avd",AVD,"-port",str(port),"-no-window","-no-audio",*flags]
        s.log=open(f"{RAW}/{tag}-{port}.log","wb"); s.t0=time.time()
        s.p=sp.Popen(s.args,stdout=s.log,stderr=sp.STDOUT,start_new_session=True)
    def wait(s,limit=400):
        s.boot=s.ready=None
        while time.time()-s.t0<limit:
            if s.p.poll() is not None: raise RuntimeError(f"{s.tag} emulator exited {s.p.returncode}")
            if s.boot is None and adb(s.port,"shell","getprop","sys.boot_completed",t=5).strip()=="1": s.boot=time.time()-s.t0
            if s.boot and "package:" in adb(s.port,"shell","pm","path","android",t=5): s.ready=time.time()-s.t0; return
            time.sleep(.2)
        raise RuntimeError(f"{s.tag} boot timeout")
    def pid(s):
        for l in sh(["ps","-axo","pid=,command="]).splitlines():
            if "qemu-system" in l and AVD in l and f"-port {s.port} " in l+" ": return int(l.split()[0])
        return s.p.pid
    def cputime(s):
        v=sh(["ps","-p",str(s.pid()),"-o","time="]).strip(); x=0.0
        for q in v.split(":"): x=x*60+float(q)
        return x
    def measure(s,**extra):
        pid=s.pid(); c0,t0=s.cputime(),time.time(); time.sleep(30); cpu=(s.cputime()-c0)/(time.time()-t0)
        fp=sh(["footprint","--format","bytes","-p",str(pid)]); m=re.search(r"phys_footprint:\s*(\d+)",fp)
        vm=sh(["vmmap","-w",str(pid)],120)
        open(f"{RAW}/{s.tag}-{s.port}.footprint.txt","w").write(fp)
        open(f"{RAW}/{s.tag}-{s.port}.vmmap.txt","w").write(vm)
        mi=adb(s.port,"shell","dumpsys","meminfo","-s"); full=adb(s.port,"shell","dumpsys","meminfo",t=90)
        open(f"{RAW}/{s.tag}-{s.port}.meminfo.txt","w").write(mi+"\n=====\n"+full)
        used=re.search(r"Used RAM:\s*([\d,]+)K",full); tot=re.search(r"Total RAM:\s*([\d,]+)K",full)
        log(dict(kind="run",tag=s.tag,port=s.port,flags=s.args[7:],boot_s=round(s.boot,1),ready_s=round(s.ready,1),
          footprint_mb=round(int(m[1])/1048576) if m else None, dirty_mb=round(int(re.search(r"Footprint: (\d+)",fp)[1])/1048576), rss_mb=round(int(sh(["ps","-p",str(pid),"-o","rss="]).strip() or 0)/1024),
          idle_cpu_cores=round(cpu,2),guest_ps=len(adb(s.port,"shell","ps","-A").splitlines()),
          guest_used_mb=round(int(used[1].replace(",",""))/1024) if used else None,
          guest_total_mb=round(int(tot[1].replace(",",""))/1024) if tot else None,
          ram_img=[l for l in vm.splitlines() if "ram.img" in l][:3],**extra))
    def stop(s,limit=150):
        t=time.time(); adb(s.port,"emu","kill")
        try: s.p.wait(limit)
        except sp.TimeoutExpired: s.p.terminate(); s.p.wait(30); print("had to terminate",s.tag)
        s.log.close(); print(f"stopped {s.tag} in {time.time()-t:.1f}s",flush=True)
def single(tag,flags,settle=None,measure=True,after=None):
    guard(tag); e=Emu(5560,flags,tag)
    try:
        e.wait(); time.sleep(SETTLE if settle is None else settle)
        if measure: e.measure()
        if after: after(e)
    finally: e.stop()
def copies(tag,flags,n=3):
    guard(tag); es=[]
    try:
        for i in range(n):
            e=Emu(5560+2*i,flags,tag); es.append(e); e.wait(); time.sleep(10); guard(f"{tag} after copy {i+1}")
        time.sleep(SETTLE)
        for e in es: e.measure(copies=n)
        guard(tag+" settled")
    finally:
        for e in es:
            try: e.stop()
            except Exception as x: print("stop error",x)
STOCK=["-no-snapshot"]; LOW=["-lowram","-memory","1536","-gpu","host","-camera-back","none","-camera-front","none","-no-boot-anim"]
def slim_on(e):
    o=sh([SLIM,"on",f"emulator-{e.port}"],400); open(RAW+"/avdslim-on.txt","w").write(o); print(o[-900:])
def bake():
    guard("bake"); t=time.time(); o=sh([SLIM,"bake",AVD,"--headless"],900); open(RAW+"/avdslim-bake.txt","w").write(o); print(o[-700:]); print(f"bake {time.time()-t:.0f}s")
STEPS={
 "first":lambda:single("first",STOCK,settle=180),
 "stock":lambda:[single(f"stock{i}",STOCK) for i in(1,2,3)],
 "host":lambda:[single(f"stockhost{i}",STOCK+["-gpu","host"]) for i in(1,2)],
 "on":lambda:single("on-apply",STOCK,settle=30,measure=False,after=slim_on),
 "slim":lambda:[single(f"slim{i}",STOCK) for i in(1,2,3)],
 "low":lambda:[single(f"slimlow{i}",STOCK+LOW) for i in(1,2)],
 "bake":bake,
 "named1":lambda:[single(f"named1-{i}",LOW+["-snapshot","avdslim_clean","-no-snapshot-save"]) for i in(1,2,3)],
 "named3":lambda:copies("named3",LOW+["-snapshot","avdslim_clean","-no-snapshot-save","-read-only"]),
 "mkdefault":lambda:single("mkdefault",LOW+["-no-snapshot-load"],measure=False),
 "default1":lambda:[single(f"default1-{i}",LOW+["-no-snapshot-save","-read-only"]) for i in(1,2,3)],
 "default3":lambda:copies("default3",LOW+["-no-snapshot-save","-read-only"]),
 "mkfb":lambda:single("mkfb",LOW+["-no-snapshot-load","-feature","QuickbootFileBacked"],measure=False),
 "fb1":lambda:[single(f"fb1-{i}",LOW+["-no-snapshot-save","-read-only","-feature","QuickbootFileBacked"]) for i in(1,2)],
 "fb3":lambda:copies("fb3",LOW+["-no-snapshot-save","-read-only","-feature","QuickbootFileBacked"]),
}

# ---- round 2 ----
APK="/private/tmp/claude-501/s/924738417579/scratchpad/sample/sample.apk"; PKG="dev.leansim.sample"
CFG=HOME+"/.android/avd/leansim_bench.avd/config.ini"; CFGBAK=CFG+".leansim-backup"
CAM=["-camera-back","none","-camera-front","none","-no-boot-anim"]
CI=STOCK+["-gpu","host","-memory","2560","-cores","2"]+CAM
CILOW=STOCK+["-gpu","host","-lowram","-memory","1536","-cores","2"]+CAM
def display(ci):
    t=open(CFGBAK).read()
    if ci:
        for k,v in(("width",720),("height",1280),("density",320)): t=re.sub(rf"(?m)^hw\.lcd\.{k}=.*$",f"hw.lcd.{k}={v}",t)
    open(CFG,"w").write(t)
def quiet(limit=120,target=12):
    t=time.time()
    while os.getloadavg()[0]>target and time.time()-t<limit: time.sleep(5)
    print(f"waited {time.time()-t:.0f}s, load {os.getloadavg()[0]:.1f}",flush=True)
def mem(e):
    fp=sh(["footprint","--format","bytes","-p",str(e.pid())])
    return dict(footprint_mb=round(int(re.search(r"phys_footprint:\s*(\d+)",fp)[1])/1048576),dirty_mb=round(int(re.search(r"Footprint: (\d+)",fp)[1])/1048576))
def launch(e):
    t=time.time(); o=adb(e.port,"install","-r","-t","-g",APK,t=120); inst=time.time()-t
    if "Success" not in o: raise RuntimeError("install: "+o)
    w=adb(e.port,"shell","am","start","-W","-S","-n",PKG+"/.Main",t=60); m=re.search(r"TotalTime: (\d+)",w)
    return round(inst,2),int(m[1]) if m else None
def load(e,secs=60):
    inst,start=launch(e); time.sleep(3)
    size=re.findall(r"(\d+)x(\d+)",adb(e.port,"shell","wm","size"))[-1]; W,H=map(int,size)
    adb(e.port,"shell","dumpsys","gfxinfo",PKG,"reset"); before=mem(e); c0,t0=e.cputime(),time.time()
    n=adb(e.port,"shell",f"e=$(($(date +%s)+{secs})); n=0; while [ $(date +%s) -lt $e ]; do input swipe {W//2} {H*3//4} {W//2} {H//4} 200; n=$((n+1)); done; echo $n",t=secs+60).strip()
    cpu=(e.cputime()-c0)/(time.time()-t0); after=mem(e); g=adb(e.port,"shell","dumpsys","gfxinfo",PKG)
    open(f"{RAW}/{e.tag}-gfxinfo.txt","w").write(g); png=sp.run([ADB,"-s",f"emulator-{e.port}","exec-out","screencap","-p"],stdout=sp.PIPE,timeout=30).stdout; open(f"{RAW}/{e.tag}-load.png","wb").write(png)
    f=lambda r:(lambda m:m[1] if m else None)(re.search(r,g))
    log(dict(kind="load",tag=e.tag,size=f"{W}x{H}",install_s=inst,start_ms=start,swipes=n,load_cpu_cores=round(cpu,2),before=before,after=after,
      frames=f(r"Total frames rendered: (\d+)"),janky=f(r"Janky frames: (.*)"),p50=f(r"50th percentile: (\S+)"),p90=f(r"90th percentile: (\S+)"),p99=f(r"99th percentile: (\S+)"),
      foreground=PKG in adb(e.port,"shell","dumpsys","activity","activities"),host_load=os.getloadavg()[0]))
def run2(tag,flags): quiet(); single(tag,flags,after=load)
def reset(e):
    snap="r2clean"; m0=mem(e); t=time.time(); o=adb(e.port,"emu","avd","snapshot","save",snap,t=300).strip(); log(dict(kind="snapsave",tag=e.tag,s=round(time.time()-t,2),out=o,mem_before=m0,mem_after=mem(e)))
    for i in range(1,6):
        launch(e); adb(e.port,"shell","touch","/data/local/tmp/r2marker"); 
        for _ in range(5): adb(e.port,"shell","input","swipe","360","960","360","320","200")
        dirt=mem(e); up0=adb(e.port,"shell","cat","/proc/uptime").split()[0]; had="r2marker" in adb(e.port,"shell","ls","/data/local/tmp/r2marker") 
        t=time.time(); o=adb(e.port,"emu","avd","snapshot","load",snap,t=300).strip(); cmd=time.time()-t; ready=None
        while time.time()-t<180:
            if "package:" in adb(e.port,"shell","pm","path","android",t=5): ready=time.time()-t; break
            time.sleep(.1)
        up1=adb(e.port,"shell","cat","/proc/uptime").split(); ls=adb(e.port,"shell","ls","/data/local/tmp/r2marker"); app=adb(e.port,"shell","pm","path",PKG).strip(); png=sp.run([ADB,"-s",f"emulator-{e.port}","exec-out","screencap","-p"],stdout=sp.PIPE,timeout=30).stdout; open(f"{RAW}/{e.tag}-reset{i}.png","wb").write(png)
        now=mem(e); time.sleep(20); log(dict(kind="reset",tag=e.tag,i=i,cmd_s=round(cmd,2),ready_s=round(ready,2) if ready else None,out=o,marker_before=had,marker_gone="No such file" in ls,uptime_before=up0,uptime_after=up1[:1],app_after=app,mem_used=dirt,mem_after=now,mem_after_20s=mem(e),alive=e.p.poll() is None))
    e.measure(after_resets=5)
def slim_off(e):
    o=sh([SLIM,"off",f"emulator-{e.port}"],400); open(RAW+"/avdslim-off.txt","w").write(o); print(o[-900:]); print("still disabled:",len(adb(e.port,"shell","pm","list","packages","-d").splitlines()))
STEPS.update({
 "dci":lambda:display(True),"dstock":lambda:display(False),
 "ci":lambda:[run2(f"ci{i}",CI) for i in(1,2,3)],
 "cilow":lambda:[run2(f"cilow{i}",CILOW) for i in(1,2)],
 "pool":lambda:[quiet(),single("pool",CI,settle=60,measure=False,after=reset)],
 "off":lambda:single("off-apply",STOCK,settle=30,measure=False,after=slim_off),
 "stock2":lambda:[run2(f"stock2-{i}",STOCK) for i in(1,2,3)],
})

RO=CI[1:]+["-snapshot","r2clean","-no-snapshot-save","-read-only"]
def relaunch():
    """Reset alternative: throwaway -read-only worker, killed and started again from the snapshot."""
    quiet(); guard("relaunch"); e=Emu(5560,RO,"relaunch0"); e.wait()
    try:
        r=sp.run([ADB,"-s","emulator-5560","emu","avd","snapshot","load","r2clean"],stdout=sp.PIPE,stderr=sp.STDOUT,timeout=120)
        log(dict(kind="ro-load",out=r.stdout.decode().strip(),adb_exit=r.returncode))
        for i in range(1,6):
            launch(e); adb(5560,"shell","touch","/data/local/tmp/r2marker"); dirt=mem(e); t=time.time(); e.stop(); k=time.time()-t
            e=Emu(5560,RO,f"relaunch{i}"); e.wait(); total=time.time()-t; ls=adb(5560,"shell","ls","/data/local/tmp/r2marker"); up=adb(5560,"shell","cat","/proc/uptime").split()[:1]; app=adb(5560,"shell","pm","path",PKG).strip(); now=mem(e); time.sleep(20)
            log(dict(kind="relaunch",i=i,kill_s=round(k,2),ready_s=round(e.ready,2),total_s=round(total,2),restored=restored(f"relaunch{i}"),marker_gone="No such file" in ls,uptime=up,app_after=app,mem_used=dirt,mem_after=now,mem_after_20s=mem(e)))
    finally: e.stop()
STEPS["relaunch"]=relaunch

def livereset():
    """Worker started from the snapshot (writable, nothing saved on exit), then reset live 3 times."""
    quiet(); guard("livereset"); e=Emu(5560,[f for f in RO if f!="-read-only"],"livereset"); e.wait()
    try:
        time.sleep(20); log(dict(kind="live0",ready_s=round(e.ready,2),mem=mem(e)))
        for i in(1,2,3):
            launch(e); adb(5560,"shell","pm","uninstall",PKG); adb(5560,"shell","touch","/data/local/tmp/r2marker"); m0=mem(e); t=time.time()
            o=adb(5560,"emu","avd","snapshot","load","r2clean",t=300).strip(); ready=None
            while time.time()-t<120:
                if "package:" in adb(5560,"shell","pm","path","android",t=5): ready=time.time()-t; break
                time.sleep(.1)
            ls=adb(5560,"shell","ls","/data/local/tmp/r2marker"); app=adb(5560,"shell","pm","path",PKG).strip(); time.sleep(20)
            log(dict(kind="livereset",i=i,out=o,ready_s=round(ready,2) if ready else None,marker_gone="No such file" in ls,uninstalled_app_back=app.startswith("package:"),mem_used=m0,mem_after_20s=mem(e)))
    finally: e.stop()
STEPS["livereset"]=livereset
STEPS["hostload"]=lambda:[run2(f"hostload{i}",STOCK+["-gpu","host"]) for i in(1,2)]

def restored(tag): return "Successfully loaded snapshot" in open(f"{RAW}/{tag}-5560.log",errors="replace").read()
def hwini():
    t=open(os.path.dirname(CFG)+"/hardware-qemu.ini").read(); return {k:re.search(rf"(?m)^{re.escape(k)} = (.*)$",t)[1] for k in("hw.ramSize","hw.cpu.ncore","hw.lcd.width")}
def rostale():
    """Does a -read-only start restore when the last writable run used another config, and after a matching one?"""
    for tag,fl in(("ro-stale",RO),("rw-prime",[f for f in RO if f!="-read-only"]),("ro-primed",RO)):
        h=hwini(); e=Emu(5560,fl,tag)
        try: e.wait(); time.sleep(3); log(dict(kind="rocheck",tag=tag,ready_s=round(e.ready,2),restored=restored(tag),hw_before=h,hw_after=hwini()))
        finally: e.stop()
STEPS["rostale"]=rostale
if __name__=="__main__":
    assert "emulator-5560" not in sh([ADB,"devices"]),"our port is in use"
    for s in sys.argv[1:]: print("==",s,time.strftime("%H:%M:%S"),flush=True); STEPS[s]()
