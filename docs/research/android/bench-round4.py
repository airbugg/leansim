#!/usr/bin/env python3
"""Round 4: how many emulators can run the Now in Android suite at once. Only touches leansim_bench on ports 5560-5568.
Usage: WINDOW_MIN=85 round4.py STEP...   Steps run in order; a sweep level is skipped when it would not fit in the window."""
import json, os, re, subprocess as sp, sys, threading, time
import bench as b, round3 as r3
from bench import adb, log, sh, Emu, host, mem, STOCK, CI, CILOW, RAW, SLIM
from round3 import vmstat, swap_mb, level, others, uninstall, restored_port, hwini, PKG, TPKG, RUNNER
HERE=os.path.dirname(os.path.abspath(__file__)); r3.APK=HERE+"/apk/app-demo-debug.apk"; r3.TAPK=HERE+"/apk/app-demo-debug-androidTest.apk"
T0=float(os.environ.get("T0",time.time())); WINDOW=float(os.environ.get("WINDOW_MIN","85"))*60; LEVEL_S=int(os.environ.get("LEVEL_S","300"))
left=lambda: WINDOW-(time.time()-T0)
def ro(flags,snap): return flags[1:]+["-snapshot",snap,"-no-snapshot-save","-read-only"]
def rw(flags,snap): return flags[1:]+["-snapshot",snap,"-no-snapshot-save"]
def background():
    """Other emulators and iOS simulators, seen only through ps."""
    ls=sh(["ps","-axo","pcpu=,rss=,command="]).splitlines()
    em=[(float(l.split()[0]),int(l.split()[1])//1024,l.split("-avd ")[1].split()[0]) for l in ls if "qemu-system" in l and "-avd " in l and b.AVD not in l]
    sim=[l for l in ls if "CoreSimulator" in l and "RuntimeRoot" in l]
    return dict(emulators=[dict(avd=a,cpu_pct=c,rss_mb=m) for c,m,a in em],ios_sim_processes=len(sim),ios_sim_cpu_pct=round(sum(float(l.split()[0]) for l in sim),1),ios_sims=sum("launchd_sim" in l for l in ls))
def snap_host(where): log(dict(kind="host",round=4,where=where,t=time.strftime("%H:%M:%S"),window_left_min=round(left()/60,1),background=background(),**host()))
class Loop(threading.Thread):
    """Installs once, waits for the common start, then loops the suite until the end time, stamping each finished test."""
    def __init__(s,e,gate): super().__init__(); s.e,s.gate=e,gate; s.ok=[]; s.bad=[]; s.passes=0; s.err=None; s.inst=None; s.end=None; s.stopf=threading.Event(); s.p=None
    def run(s):
        try: s.inst=r3.install(s.e)
        except Exception as x: s.err=str(x)[:300]
        try: s.gate.wait(400)
        except threading.BrokenBarrierError: s.err=s.err or "start gate broken"; return
        if s.err: return
        f=open(f"{RAW}/{s.e.tag}-{s.e.port}-instr.txt","w")
        while time.time()<s.end and not s.stopf.is_set():
            adb(s.e.port,"shell","am","force-stop",PKG); adb(s.e.port,"shell","pm","clear",PKG)
            s.p=sp.Popen([b.ADB,"-s",f"emulator-{s.e.port}","shell","am","instrument","-w","-r",f"{TPKG}/{RUNNER}"],stdout=sp.PIPE,stderr=sp.STDOUT,text=True,errors="replace")
            n=s.feed(s.p.stdout,f); s.p.wait()
            if n==0 and not s.stopf.is_set() and time.time()<s.end: s.bad.append((time.time(),"no test finished in this pass")); time.sleep(2)
        f.close()
    def feed(s,lines,f):
        name=None; n=0
        for l in lines:
            f.write(l); m=re.match(r"INSTRUMENTATION_STATUS: test=(\S+)",l)
            if m: name=m[1]
            m=re.match(r"INSTRUMENTATION_STATUS_CODE: (-?\d+)",l)
            if m and m[1]=="0": s.ok.append(time.time()); n+=1
            elif m and m[1] in("-1","-2"): s.bad.append((time.time(),name)); n+=1
            elif "Process crashed" in l: s.bad.append((time.time(),"process crashed"))
            elif re.match(r"OK \(",l): s.passes+=1
        return n
    def halt(s):
        s.stopf.set()
        if s.p and s.p.poll() is None: s.p.terminate()
class Watch(threading.Thread):
    """Every ~3 s: memory of each emulator, pressure, swap, load. Sets .critical at pressure level 4 or under 12 GB free disk."""
    def __init__(s,es): super().__init__(); s.es=es; s.rows=[]; s.on=True; s.critical=False
    def run(s):
        while s.on:
            m=[]
            for e in list(s.es):
                try: m.append(mem(e))
                except Exception: m.append(None)
            h=host(); s.rows.append(dict(t=time.time(),m=m,level=h["level"],free=h["free_pct"],swap=swap_mb(),load=h["load"]))
            if h["level"]>=4 or h["disk_gb"]<12: s.critical=True
            time.sleep(3)
def one_level(tag,flags,n,snapped):
    snap_host(f"{tag}-x{n}"); es=[]; w=Watch(es); w.start(); loops=[]; v0,s0=vmstat(),swap_mb(); t0=time.time(); early=None
    try:
        for i in range(n):
            e=Emu(5560+2*i,flags,f"{tag}-x{n}"); es.append(e); e.wait()
            if snapped and not restored_port(e): raise RuntimeError(f"{e.port} cold booted instead of restoring")
            if w.critical: early="critical while starting"; break
        up=time.time()-t0; ready=[round(e.ready,1) for e in es]
        if not early:
            time.sleep(20); start={}
            def go(): start.update(t=time.time(),cpu=[e.cputime() for e in es],v=vmstat(),swap=swap_mb()); [setattr(l,"end",start["t"]+LEVEL_S) for l in loops]
            gate=threading.Barrier(n,action=go); loops=[Loop(e,gate) for e in es]; [l.start() for l in loops]
            while any(l.is_alive() for l in loops) and not start: time.sleep(.2)
            while start and time.time()<start["t"]+LEVEL_S and any(l.is_alive() for l in loops):
                if w.critical: early="critical while testing"; break
                time.sleep(.5)
            t1=time.time(); cpu=[e.cputime() for e in es]; v1,s1=vmstat(),swap_mb(); [l.halt() for l in loops]; [l.join(60) for l in loops]
            a=start.get("t",t1); dt=max(t1-a,.001); rows=[r for r in w.rows if a<=r["t"]<=t1] or w.rows[-1:]
            ok=[sum(a<=x<=t1 for x in l.ok) for l in loops]; bad=[[x[1] for x in l.bad if a<=x[0]<=t1] for l in loops]
            full=[r for r in rows if len(r["m"])==n and all(r["m"])]; mb=lambda v,k:round((v1[k]-v[k])*16384/1048576)
            log(dict(kind="level",round=4,tag=tag,n=n,early_stop=early,window_s=round(dt,1),up_s=round(up,1),ready_s=ready,install_s=[l.inst for l in loops],tests_passed=ok,tests_failed=bad,errors=[l.err for l in loops],full_passes=[l.passes for l in loops],
              tests_per_min=round(sum(ok)/dt*60,1),cpu_cores=[round((y-x)/dt,2) for x,y in zip(start.get("cpu",cpu),cpu)],peak_total_footprint_mb=max([sum(x["footprint_mb"] for x in r["m"]) for r in full] or [0]),peak_total_dirty_mb=max([sum(x["dirty_mb"] for x in r["m"]) for r in full] or [0]),
              levels={str(k):sum(r["level"]==k for r in rows) for k in(1,2,4)},min_free_pct=min(r["free"] for r in rows),load_mean=round(sum(r["load"] for r in rows)/len(rows),1),load_max=round(max(r["load"] for r in rows),1),
              swap_before_mb=s0,swap_end_mb=s1,swapout_test_mb=mb(start.get("v",v1),"swapouts"),swapin_test_mb=mb(start.get("v",v1),"swapins"),swapout_total_mb=mb(v0,"swapouts"),background=background()))
        else: log(dict(kind="level",round=4,tag=tag,n=n,early_stop=early,ready_s=ready,swap_before_mb=s0,swap_end_mb=swap_mb()))
    finally:
        w.on=False; w.join(); [l.halt() for l in loops]
        for e in es:
            try: e.stop()
            except Exception as x: print("stop error",x)
    normal=all(r["level"]==1 for r in w.rows); return early,normal
def sweep(tag,flags,ns,snapped,extra=None):
    ns=list(ns)
    while ns:
        n=ns.pop(0); need=LEVEL_S+90+(20 if snapped else 60)*n
        if left()<need: print(f"skip {tag}-x{n}: needs {need}s, {left():.0f}s left",flush=True); return
        early,normal=one_level(tag,flags,n,snapped); print(f"{tag}-x{n} early={early} normal={normal} left={left()/60:.1f}min",flush=True); time.sleep(20)
        if early: return
        if not ns and extra and n<extra and normal: ns=[extra]
def first():
    snap_host("first"); e=Emu(5560,STOCK,"r4-first")
    try: e.wait(); print("first boot",round(e.ready,1)); time.sleep(120)
    finally: e.stop()
def slim():
    e=Emu(5560,STOCK,"r4-slim")
    try: e.wait(); time.sleep(20); o=sh([SLIM,"on",f"emulator-{e.port}"],400); open(RAW+"/r4-avdslim-on.txt","w").write(o); print(o[-300:]); print("disabled:",len(adb(5560,"shell","pm","list","packages","-d").splitlines()))
    finally: e.stop()
def template(flags,snap):
    e=Emu(5560,flags,f"{snap}-template")
    try: e.wait(); time.sleep(90); o=adb(5560,"emu","avd","snapshot","save",snap,t=300).strip(); print("save",snap,o); assert o.endswith("OK"),o
    finally: e.stop()
    e=Emu(5560,rw(flags,snap),f"{snap}-prime")
    try: e.wait(); time.sleep(3); assert restored_port(e),"prime did not restore"; print("prime",round(e.ready,2),hwini())
    finally: e.stop()
STEPS={"first":first,"stock":lambda:sweep("r4-stock",STOCK+["-read-only"],(1,2,3),False),"slim":slim,"dci":b.STEPS["dci"],
 "tlow":lambda:template(CILOW,"r4low"),"low":lambda:sweep("r4-cilow",ro(CILOW,"r4low"),(1,2,3,4),True,5),
 "tci":lambda:left()>600 and template(CI,"r4ci"),"ci":lambda:sweep("r4-ci",ro(CI,"r4ci"),(1,2,3,4),True)}
if __name__=="__main__":
    assert not any("qemu-system" in l and b.AVD in l for l in sh(["ps","-axo","command="]).splitlines()),"leansim_bench is already running"
    assert (sys.argv[1:]==["first"] or os.path.exists(r3.APK) and os.path.exists(r3.TAPK)) and os.path.exists(b.CFGBAK) and os.access(SLIM,os.X_OK)
    for p in range(5560,5570):
        assert not sh(["lsof","-nP",f"-iTCP:{p}","-sTCP:LISTEN"]).strip(),f"port {p} is in use"
    for s in sys.argv[1:]: print("==",s,time.strftime("%H:%M:%S"),f"{left()/60:.1f} min left",flush=True); STEPS[s]()
    snap_host("end")
