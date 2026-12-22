"""One client. usage: idle.py CPUS_APP CPUS_DB CPUS_LOAD ROUNDS SECONDS RATE(0: as fast as it can)"""
import sys, json, statistics, time, glob, http.client, os
sys.path.insert(0,'/work/ffi-test/bench/crud'); import run
run.APP_CPU, run.DB_CPU, run.LOAD_CPU = sys.argv[1:4]; rounds, seconds, rate = int(sys.argv[4]), float(sys.argv[5]), int(sys.argv[6])
D='/work/ffi-test/dist'; run.APPS={n:[f'../../dist/{n}/bench-crud'] for n in ('before','after')}
def deep(): return sum(int(open(f).read()) for f in glob.glob('/sys/devices/system/cpu/cpu*/cpuidle/state[2-9]/usage'))
os.sched_setaffinity(0, {int(c) for c in run.LOAD_CPU.split(',')} )
with run.database():
    for n in range(rounds):
        for app in (['before','after'],['after','before'])[n%2]:
            run.reset(); run.APP_ENV['LD_LIBRARY_PATH']=f'{D}/{app}'; p,_=run.start(app)
            c=http.client.HTTPConnection('127.0.0.1',run.PORT); t=[]; d=deep(); end=time.monotonic()+seconds; k=0; due=time.monotonic()
            while time.monotonic()<end:
                if rate:
                    due+=1/rate; time.sleep(max(0,due-time.monotonic()))
                if k%900==899: c.close()
                k+=1; a=time.perf_counter(); c.request('GET',f'/items/{k%9999+1}'); r=c.getresponse(); r.read(); t.append(time.perf_counter()-a); assert r.status==200
            d=deep()-d; run.stop(p); t.sort()
            print(json.dumps({"app":app,"round":n,"cores":sys.argv[1:4],"rate":rate or "max","requests":len(t),"rps":round(len(t)/seconds),"p50_us":round(t[len(t)//2]*1e6),"p90_us":round(t[len(t)*9//10]*1e6),"p99_us":round(t[len(t)*99//100]*1e6),"deep_sleeps_per_request":round(d/len(t),2)}),flush=True)
