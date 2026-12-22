"""Repeat stock x2 at the end of the window, on a restored (unslimmed) guest."""
import sys; import round4 as r, bench as b
def off():
    e=r.Emu(5560,r.STOCK,"r4-off")
    try: e.wait(); r.time.sleep(15); o=r.sh([r.SLIM,"off","emulator-5560"],400); print(o[-250:]); print("disabled:",len(r.adb(5560,"shell","pm","list","packages","-d").splitlines()))
    finally: e.stop()
need=75+r.LEVEL_S+90+120
print(f"left {r.left():.0f}s, need {need}s",flush=True)
if r.left()>=need: off(); b.display(False); r.sweep("r4-stock-again",r.STOCK+["-read-only"],(2,),False); r.snap_host("anchor-end")
else: print("skipped: does not fit")
