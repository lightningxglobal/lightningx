"""Paired SDK on/off WS runs. Linux 88 topology, isolated fixture only."""
import asyncio
import json
import os
from pathlib import Path
import secrets
import subprocess
import sys
import tempfile
from types import SimpleNamespace

from run_gateway_oms_baseline import Case, free_ports, pairs, run_case, run_with_idle, summarize, wait_for
from run_limit_validation import Scenario

class AuthBench:
    def __init__(self, root, enabled, args, case):
        self.root, self.enabled, self.args, self.case = root, enabled, args, case
        self.tokens = [secrets.token_hex(32) for _ in range(2)]
        self.shared = {}

    def configure(self, name, env):
        env.update(AERON_TERM_BUFFER_SPARSE_FILE="false", AERON_CLIENT_PRE_TOUCH_MAPPED_MEMORY="true")
        if name.startswith("gateway-"):
            env.update(self.shared, GATEWAY_ACCOUNT_TOKEN=self.tokens[int(name[-1])])

    def setup(self, start, env, sql, children, ready, broker_id):
        self.env = env
        broker=json.loads(Path(env["CATALOG_CONFIG"]).read_text())["catalog"]["redpanda"]["brokers"][0]
        subprocess.run(["docker","exec",broker_id,"rpk","topic","create","auth.changes","-p","1","-r","1","-X","brokers="+broker],check=True)
        port,grpc=free_ports(2)
        trust=self.root/"trust.json"
        trust.write_text(json.dumps({"0":"AUTH0","1":"AUTH1"}))
        if self.enabled:
            cfg=self.root/"projection.json"
            cfg.write_text(json.dumps(dict(grpc=f"127.0.0.1:{grpc}",brokers=broker,topic="auth.changes",secret_env="TEST_SECRET")))
            self.shared=dict(ACCOUNT_PROJECTION_CONFIG=str(cfg),TEST_SECRET=secrets.token_hex(32))
        start("account-service",ACCOUNT_PORT=str(port), ACCOUNT_GATEWAY_CONFIG=str(trust),
              AUTH0=self.tokens[0],AUTH1=self.tokens[1],ACCOUNT_TOTP_KEY=secrets.token_hex(32),**self.shared)
        wait_for(lambda:ready(port),"account service",children)

    pin_probe=Scenario.pin_probe

    def funded(self,ports,credentials,children,sql):
        for name,process in children:
            lanes=iter([6,8] if name=="gateway-0" else [7,9])
            for task in sorted(Path(f"/proc/{process.pid}/task").iterdir(),key=lambda t:int(t.name)):
                try:
                    label=(task/"comm").read_text().strip()
                    cpus=[0,1,29,31]
                    if name.startswith("gateway-"):
                        i=int(name[-1])
                        if label.startswith("gateway-aeron-"):
                            cpus=[(2 if label.endswith("s") else 4)+i]
                        elif label=="tokio-rt-worker":
                            cpus=[next(lanes,29)]
                    if name.startswith("oms-"):
                        i=int(name[-1])
                        labels=[f"oms-{i}-order-0",f"oms-{i}-order-rec",f"oms-{i}-reply-sen",f"o{i}-order-send",
                                f"o{i}-return-0",f"d{i}-persist",f"o{i}-return-recv"]
                        if label in labels:
                            cpus=[10+2*labels.index(label)+i]
                    if label=="account-sync":
                        cpus=[25 if name=="gateway-0" else 27]
                    if name=="exchange-engine" and label.startswith("match-"):
                        cpus=[24]
                    if name=="aeronmd" and label=="aeronmd":
                        cpus=[26]
                    os.sched_setaffinity(int(task.name),cpus)
                    if len(cpus)==1:
                        print(name,label,cpus,flush=True)
                except (FileNotFoundError,ProcessLookupError):
                    pass
        os.sched_setaffinity(0,[30])
        opts=dict(self.env,WS_PROBE_PORT=str(ports[0]),WS_PROBE_PATH="/api/pri/v1/ws",
                  WS_PROBE_WARMUP="10000",WS_PROBE_SAMPLES=str(self.case.samples),WS_PROBE_WORKERS="1",
                  WS_PROBE_PORTS=json.dumps([p for p,_ in credentials]),WS_PROBE_TOKENS=json.dumps([k for _,k in credentials]))
        log=self.root/"probe.log"
        with log.open("w") as out:
            code,_=asyncio.run(run_with_idle(self.args.bin_dir/"examples/ws_ack_latency",opts,[],out,90,self))
        text=log.read_text()
        print(text,flush=True)
        assert code==0 and summarize(text,self.case)["complete"]
        total=10000+self.case.samples
        wait_for(lambda:int(sql("SELECT count(*) FROM orders"))==total,"persisted orders",children)
        expected=set(pairs(self.root/"pairs.tsv"))
        rows=sql("SELECT client_order_id,id FROM orders WHERE status=2 AND filled_atoms=0")
        assert len(expected)==total and expected=={tuple(map(int,row.split("|"))) for row in rows.splitlines()}
        for name,child in children:
            fields=Path(f"/proc/{child.pid}/stat").read_text().rsplit(")",1)[1].split()
            print("resources",name,"cpu_s",(int(fields[11])+int(fields[12]))/os.sysconf("SC_CLK_TCK"),"rss_pages",fields[21])
        return {"passed":True}

if __name__=="__main__":
    args=SimpleNamespace(bin_dir=Path(sys.argv[1]).resolve(),aeronmd=Path("/usr/local/bin/aeronmd"),
                         interval=1000,ipc_term_length="64m")
    case=Case("pipeline-auth",2,8,args.interval,40000,True,1,2)
    os.environ["OMS_BENCH_MARKS"]="feed"
    assert sys.argv[2] in ("off","on")
    with tempfile.TemporaryDirectory() as tmp:
        root=Path(tmp)
        try:
            print(run_case(case,"split",args,root,root/"ipc",scenario=AuthBench(root,sys.argv[2]=="on",args,case)))
        except Exception:
            for log in root.glob("*.log"):
                print(log.name,log.read_text(errors="replace")[-450:])
            raise
