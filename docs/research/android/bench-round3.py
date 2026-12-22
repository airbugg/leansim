#!/usr/bin/env python3
"""Round 3 on leansim_bench: a real instrumented suite, a concurrency sweep and 30 pool resets. Usage: round3.py STEP..."""
import os, re, statistics as st, sys, threading, time, subprocess as sp
import bench as b
from bench import adb, log, sh, Emu, guard, host, mem, quiet, restored, hwini, RAW, CI, CILOW, STOCK, CAM
NIA=os.path.dirname(os.path.abspath(__file__))+"/nia/nowinandroid/app/build/outputs/apk"
APK=NIA+"/demo/debug/app-demo-debug.apk"; TAPK=NIA+"/androidTest/demo/debug/app-demo-debug-androidTest.apk"
PKG="com.google.samples.apps.nowinandroid.demo.debug"; TPKG=PKG+".test"; RUNNER="com.google.samples.apps.nowinandroid.core.testing.NiaTestRunner"
SNAP="r3low"; LOWRO=CILOW[1:]+["-snapshot",SNAP,"-no-snapshot-save","-read-only"]; LOWRW=[f for f in LOWRO if f!="-read-only"]
STOCKRO=STOCK+["-read-only"]; REPS=int(os.environ.get("REPS","3"))
def vmstat():
    t=sh(["vm_stat"]); g=lambda k:int(re.search(rf"{k}:\s+(\d+)",t)[1])
    return dict(swapouts=g("Swapouts"),swapins=g("Swapins"),avail_mb=round((g("Pages free")+g("Pages inactive")+g("Pages purgeable"))*16384/1048576))
def swap_mb(): return float(re.search(r"used = ([\d.]+)M",sh(["sysctl","-n","vm.swapusage"]))[1])
def level(): return int(sh(["sysctl","-n","kern.memorystatus_vm_pressure_level"]))
def others(): return [l.split("-avd ")[1].split()[0] for l in sh(["ps","-axo","command="]).splitlines() if "qemu-system" in l and "-avd " in l and b.AVD not in l]
class Sampler:
    """Every ~3 s: footprint and dirty of each emulator, pressure level, swap and load. Peaks are over the sampled window."""
    def __init__(s,es): s.es=es; s.rows=[]; s.on=True; s.th=threading.Thread(target=s.run); s.v0=vmstat(); s.sw0=swap_mb(); s.t0=time.time(); s.c0=[e.cputime() for e in es]; s.th.start()
    def run(s):
        while s.on:
            m=[]
            for e in s.es:
                try: m.append(mem(e))
                except Exception: m.append(None)
            s.rows.append(dict(t=time.time()-s.t0,m=m,level=level(),swap=swap_mb(),load=os.getloadavg()[0],avail=vmstat()["avail_mb"])); time.sleep(3)
    def stop(s):
        dt=time.time()-s.t0; cpu=[round((e.cputime()-c)/dt,2) for e,c in zip(s.es,s.c0)]; s.on=False; s.th.join(); v=vmstat()
        tot=[sum(x["footprint_mb"] for x in r["m"]) for r in s.rows if all(r["m"])]; totd=[sum(x["dirty_mb"] for x in r["m"]) for r in s.rows if all(r["m"])]
        pk=lambda i,k:max([r["m"][i][k] for r in s.rows if r["m"][i]] or [0])
        lv=[r["level"] for r in s.rows]
        return dict(window_s=round(dt,1),samples=len(s.rows),cpu_cores=cpu,peak_footprint_mb=[pk(i,"footprint_mb") for i in range(len(s.es))],peak_dirty_mb=[pk(i,"dirty_mb") for i in range(len(s.es))],
          peak_total_footprint_mb=max(tot or [0]),peak_total_dirty_mb=max(totd or [0]),max_level=max(lv),warn_share=round(sum(l>=2 for l in lv)/len(lv),2),min_avail_mb=min(r["avail"] for r in s.rows),
          swap_start_mb=s.sw0,swap_max_mb=max(r["swap"] for r in s.rows),swapout_mb=round((v["swapouts"]-s.v0["swapouts"])*16384/1048576),swapin_mb=round((v["swapins"]-s.v0["swapins"])*16384/1048576),load_max=round(max(r["load"] for r in s.rows),1),other_emulators=others())
def install(e):
    t=time.time()
    for a in(APK,TAPK):
        o=adb(e.port,"install","-r","-t","-g",a,t=240)
        if "Success" not in o: raise RuntimeError(f"install on {e.port}: {o[-300:]}")
    return round(time.time()-t,1)
def uninstall(e):
    for p in(TPKG,PKG): adb(e.port,"uninstall",p,t=60)
def suite(e,name,limit=900):
    adb(e.port,"shell","pm","clear",PKG); t=time.time()
    o=adb(e.port,"shell","am","instrument","-w","-r",f"{TPKG}/{RUNNER}",t=limit); wall=time.time()-t
    open(f"{RAW}/{name}-instr.txt","w").write(o)
    ok=re.search(r"OK \((\d+) tests?\)",o); bad=re.search(r"Tests run: (\d+),\s+Failures: (\d+)",o)
    failed=re.findall(r"INSTRUMENTATION_STATUS: test=(\S+)(?:(?!INSTRUMENTATION_STATUS_CODE).)*?INSTRUMENTATION_STATUS_CODE: -[12]\b",o,re.S)
    return dict(wall_s=round(wall,1),run=int(ok[1]) if ok else int(bad[1]) if bad else None,failures=0 if ok else int(bad[2]) if bad else None,failed=sorted(set(failed)),crashed="Process crashed" in o or "TIMEOUT"==o)
def module(tag,flags,reps=REPS,settle=60):
    quiet(); guard(tag); e=Emu(5560,flags,tag)
    try:
        e.wait(); time.sleep(settle); idle=mem(e); inst=install(e)
        for i in range(1,reps+1):
            s=Sampler([e]); r=suite(e,f"{tag}-{i}"); log(dict(kind="suite",round=3,tag=tag,i=i,install_s=inst if i==1 else None,ready_s=round(e.ready,1),idle=idle,**r,**s.stop()))
        uninstall(e)
    finally: e.stop()
def sweep(tag,flags,ns,stop_on_swap):
    for n in ns:
        t=time.time()
        while level()>=2 and time.time()-t<180: time.sleep(5)
        quiet(60); guard(f"{tag}-x{n}"); es=[]; stop=False
        try:
            s0=dict(level=level(),swap=swap_mb(),v=vmstat()); t0=time.time()
            for i in range(n): e=Emu(5560+2*i,flags,f"{tag}-x{n}"); es.append(e); e.wait(); guard(f"{tag}-x{n} up {i+1}")
            up=time.time()-t0; time.sleep(20); s=Sampler(es); out=[None]*n; inst=[None]*n; t1=time.time()
            def go(i):
                try: inst[i]=install(es[i]); out[i]=[suite(es[i],f"{tag}-x{n}-{es[i].port}-{k}") for k in(1,2,3)]
                except Exception as x: out[i]=[dict(error=str(x)[:300])]
            th=[threading.Thread(target=go,args=(i,)) for i in range(n)]; [x.start() for x in th]; [x.join() for x in th]
            wall=time.time()-t1; r=s.stop(); passed=sum((o.get("run") or 0)-(o.get("failures") or 0) for m in out for o in m)
            so=round((vmstat()["swapouts"]-s0["v"]["swapouts"])*16384/1048576)
            log(dict(kind="sweep",round=3,tag=tag,n=n,start_level=s0["level"],up_s=round(up,1),ready_s=[round(e.ready,1) for e in es],restored=[restored_port(e) for e in es],install_s=inst,wall_s=round(wall,1),tests_passed=passed,passed_per_min=round(passed/wall*60,1),members=out,swapout_since_launch_mb=so,swap_growth_mb=round(swap_mb()-s0["swap"]),**r))
            stop=r["max_level"]>=2 or (stop_on_swap and so>=500)
            print(f"stop={stop}",flush=True)
        finally:
            for e in es:
                try: e.stop()
                except Exception as x: print("stop error",x)
        time.sleep(15)
        if stop: break
def restored_port(e): return "Successfully loaded snapshot" in open(f"{RAW}/{e.tag}-{e.port}.log",errors="replace").read()
def template():
    quiet(); guard("template"); e=Emu(5560,CILOW,"r3-template")
    try: e.wait(); uninstall(e); time.sleep(120); o=adb(5560,"emu","avd","snapshot","save",SNAP,t=300).strip(); print("save",o,mem(e)); assert o.endswith("OK"),o
    finally: e.stop()
    e=Emu(5560,LOWRW,"r3-prime")
    try: e.wait(); time.sleep(3); print("prime restored",restored("r3-prime"),round(e.ready,2),hwini()); assert restored("r3-prime")
    finally: e.stop()
def resets(n=30):
    quiet(); guard("resets"); e=Emu(5560,LOWRO,"reset0"); e.wait(); rows=[]
    try:
        for i in range(1,n+1):
            t=time.time(); o=adb(5560,"install","-r","-t","-g",APK,t=240); inst=time.time()-t; w=adb(5560,"shell","am","start","-W","-n",f"{PKG}/com.google.samples.apps.nowinandroid.MainActivity",t=60); ok="Status: ok" in w
            adb(5560,"shell","echo lease > /data/local/tmp/r3marker; settings put global leansim_r3 lease; sync"); had="r3marker" in adb(5560,"shell","ls","/data/local/tmp") and adb(5560,"shell","settings","get","global","leansim_r3").strip()=="lease"
            used=mem(e); t=time.time(); e.stop(); k=time.time()-t; e=Emu(5560,LOWRO,f"reset{i}"); e.wait(); total=time.time()-t
            left=dict(file="r3marker" in adb(5560,"shell","ls","/data/local/tmp"),setting=adb(5560,"shell","settings","get","global","leansim_r3").strip()!="null",app="package:" in adb(5560,"shell","pm","path",PKG))
            r=dict(kind="reset30",round=3,i=i,install_s=round(inst,2),installed="Success" in o,launched=ok,markers_set=had,kill_s=round(k,2),ready_s=round(e.ready,2),total_s=round(total,2),restored=restored_port(e),uptime=float(adb(5560,"shell","cat","/proc/uptime").split()[0]),left=left,mem_used=used,mem_after=mem(e),load=round(os.getloadavg()[0],1),level=level(),swap=swap_mb()); rows.append(r); log(r)
        t=sorted(r["total_s"] for r in rows); q=lambda p:t[min(len(t)-1,max(0,-(-len(t)*p//100)-1))]
        log(dict(kind="reset30-summary",round=3,n=len(t),p50=st.median(t),p95=q(95),max=t[-1],cold_boots=sum(not r["restored"] for r in rows),leaks=sum(any(r["left"].values()) for r in rows),other_emulators=others()))
    finally: e.stop()
STEPS={"mstock":lambda:module("r3-stock",STOCK),"mci":lambda:module("r3-ci",CI),"mlow":lambda:module("r3-cilow",CILOW),
 "sstock":lambda:sweep("r3-sw-stock",STOCKRO,(1,2,3,4),True),"slow":lambda:sweep("r3-sw-cilow",LOWRO,(1,2,3,4),False),"template":template,"resets":resets,
 "on":b.STEPS["on"],"off":b.STEPS["off"],"dci":b.STEPS["dci"],"dstock":b.STEPS["dstock"]}

def prime():
    e=Emu(5560,LOWRW,"r3-prime2")
    try: e.wait(); time.sleep(3); print("prime restored",restored("r3-prime2"),round(e.ready,2),hwini()); assert restored("r3-prime2")
    finally: e.stop()
def calm(limit=720,free=60):
    t=time.time(); ok=0
    while time.time()-t<limit and ok<6:
        h=host(); ok=ok+1 if h["level"]==1 and h["free_pct"]>=free else 0; time.sleep(5)
    h=host(); print(f"calm wait {time.time()-t:.0f}s ok={ok>=6} free={h['free_pct']} level={h['level']}",flush=True)
STEPS.update(prime=prime,calm=calm,slow2=lambda:sweep("r3-sw-cilow2",LOWRO,(1,2,3,4),False))
if __name__=="__main__":
    assert "emulator-5560" not in sh([b.ADB,"devices"]); print("other emulators:",others())
    for s in sys.argv[1:]: print("==",s,time.strftime("%H:%M:%S"),flush=True); STEPS[s]()
