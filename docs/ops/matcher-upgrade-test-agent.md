# Agent 指南：验证撮合主备切换和滚动升级

接到“验证主备切换、热升级、快照/WAL 恢复”的任务时，从仓库根目录执行本指南。目标是在持续来单的情况下，用独立订阅者核对切换前后的每笔业务输出，并确认两个旧进程已被指定版本替换。线上值班操作使用 [matcher-hot-switch-upgrade.md](matcher-hot-switch-upgrade.md)。

## 1. 先确定这次要验证哪两个版本

- **v1** 取实际待升级版本，**v2** 取拟发布提交。记录两者的 Git SHA、是否有未提交补丁，以及 Aeron wrapper 版本。两版都要支持双进程主撮合定序、输入覆盖与交权协议。把同一构建复制为两个文件只能验证进程替换，报告中不能据此宣称跨版本兼容。
- **迁移边界**。旧三进程版的 ingress 和 worker 协议与双进程版不同。在单独的副本验证读取旧 WAL、恢复快照和业务对账；不能将旧 worker 直接作为本指南的 v1。迁移到已有非零历史需要经过验证的接权方案。功能演练使用全新独立历史。
- **演练范围**。真实 Linux Aeron IPC、a/b 两个撮合进程、管理服务、两个模拟 OMS 的独立发单进程和外部回报观察者，品种为 BTC_USDT。PG writer 完成迁移后退出。真实 OMS、网关、资金、仓位、整机故障和异机复制须分别提供运行证据。

两槽必须支持 Catalog 定序拒绝标记，并使用同一批准版本。演练在隔离库上启动 lightning-data 和独立的 catalog.events broker，默认使用 pg-writer 同目录的 lightning-data，也可以传 `--lightning-data`。本地需要 Redpanda v24.3.7 镜像。不要把尚未支持标记的旧二进制放进这个演练充当旧主。控制器和两槽必须一起部署支持目录的版本。

## 2. 准备 Linux 88 和测试二进制

在测试机上操作。确认 Docker 可用、本机已有 `postgres:16`、原生 C Media Driver 可执行、两个 Rust 源码目录均能解析 Cargo 的相邻路径依赖 `../aeron-wrapper`。用 `lscpu -e=CPU,CORE,SOCKET` 核对物理核并检查其他任务的绑核。选两个空闲且不互为 SMT 兄弟的核，顺序为 **a、b**。若场上有 OMS、网关或其他压测，优先错开运行。演练不连接线上控制端口、数据库或 Aeron 目录。

开始演练前，记录 `cat /sys/devices/system/cpu/{isolated,nohz_full}`、服务 cgroup 的 `cpuset.cpus.effective` 以及进程主线程的实际掩码。cgroup 同时允许专用核与 housekeeping 核；启动 a、b 和管理服务时，把默认线程掩码设为 housekeeping，保留撮合、活动定序及 WAL 显式绑核。初始、A→B、B→A、替换进程启动后均记录两槽 PID 和管理服务 PID。用 `taskset -pc "$pid"`、`ps -T -p "$pid" -o tid,psr,comm` 和 `/proc/$pid/task/$tid/status` 的 `Cpus_allowed_list` 核对进程主线程、`matcher-admin`、`seq-*`、`match-*`、`matcher-wal*`。替换 PID 默认继承管理服务的掩码。记录 housekeeping 与 PG 的共享情况；生产宿主机按实际并发预留独立容量。完整命令见 [matcher-hot-switch-upgrade.md](matcher-hot-switch-upgrade.md#核验进程与线程的-cpu-掩码)。

以下 Bash 命令中，先设置 `OLD_TREE`、`NEW_TREE` 为两个源码目录的绝对路径，`CORES` 为已核实的两个逻辑 CPU 编号，用逗号分隔。另设 `SEQ_CORE` 和 `WAL_CORE`，分别给活动定序线程及 WAL 写入线程分配独立的物理核。命令使用私有构建目录，避免覆盖运行中的共享 release。证据目录保留给发起人。

```bash
set -euo pipefail
: "${OLD_TREE:?设置旧版目录}" "${NEW_TREE:?设置新版目录}" "${CORES:?设置 a,b 的 CPU}" "${SEQ_CORE:?设置定序 CPU}" "${WAL_CORE:?设置 WAL CPU}"
EVIDENCE=$(mktemp -d "$HOME/matcher-drill-evidence.XXXXXX")
BUILD=$(mktemp -d "$HOME/matcher-drill-build.XXXXXX")
mkdir -m 700 "$BUILD/tmp"
export TMPDIR="$BUILD/tmp" PYTHONDONTWRITEBYTECODE=1
# 避免共享 sccache 服务继承本次结束后会删除的 TMPDIR。
unset RUSTC_WRAPPER
unset PYTHONOPTIMIZE
DRIVER=$(realpath "$(command -v aeronmd)")
docker image inspect postgres:16 --format '{{.Id}}' > "$EVIDENCE/pg-image.txt"
lscpu -e=CPU,CORE,SOCKET > "$EVIDENCE/cpus.txt"
printf 'match=%s sequence=%s wal=%s\n' "$CORES" "$SEQ_CORE" "$WAL_CORE" >> "$EVIDENCE/cpus.txt"
for tree in "$OLD_TREE" "$NEW_TREE"; do
  git -C "$tree" rev-parse HEAD
  git -C "$tree" status --short --untracked-files=no
  git -C "$tree/../aeron-wrapper" rev-parse HEAD
done > "$EVIDENCE/revisions.txt"
(cd "$NEW_TREE" && python3 -m unittest discover -s scripts -p 'test_matcher*.py')
(cd "$NEW_TREE" && CARGO_TARGET_DIR="$BUILD/new" cargo test --locked --release -p lightning-matching-core -p lightning-transport --lib)
(cd "$NEW_TREE" && CARGO_TARGET_DIR="$BUILD/new" cargo test --locked --release -p lightning-matching-engine --bin exchange-engine -- --skip pg_seed_)
(cd "$OLD_TREE" && CARGO_TARGET_DIR="$BUILD/old" cargo build --locked --release --bin exchange-engine)
(cd "$NEW_TREE" && CARGO_TARGET_DIR="$BUILD/new" cargo build --locked --release --bin exchange-engine --bin pg-writer --bin lightning-data --example matcher_upgrade_probe)
OLD="$BUILD/old/release/exchange-engine"
NEW="$BUILD/new/release/exchange-engine"
PROBE="$BUILD/new/release/examples/matcher_upgrade_probe"
WRITER="$BUILD/new/release/pg-writer"
sha256sum "$OLD" "$NEW" "$PROBE" "$WRITER" "$DRIVER" > "$EVIDENCE/binaries.sha256"
```

上面的引擎单测显式排除了两项 pg_seed_。验证 PG 初始化路径时，在本轮单独创建的空库上显式设置 DATABASE_URL，先用 `psql "$DATABASE_URL" -XAtc "select current_database()"` 核对库名，再在 NEW_TREE 执行 `CARGO_TARGET_DIR="$BUILD/new" cargo test --locked --release -p lightning-matching-engine --bin exchange-engine pg_seed_ -- --nocapture`。核对实际执行两项且输出中没有 skip；无法提供专属 PG 时记录这两项未验证。禁止使用生产连接串。任一层失败先排查该层。确保 Python 断言开启，演练的完整性检查依赖 `assert`。

## 3. 执行演练

继续使用同一 Bash 会话。每次调用均创建独立的 PG、IPC、控制目录、快照和 WAL。运行一轮，核对日志及清理结果，再进入下一轮。耗时、回报间隔和订单数量以本轮输出为准。

```bash
run_drill() {
  local label=$1
  shift
  python3 -u "$NEW_TREE/test-suite/matcher_upgrade.py" \
    --engine "$OLD" --replacement "$NEW" \
    --pg-writer "$WRITER" --driver "$DRIVER" --probe "$PROBE" \
    --cores "$CORES" --sequence-core "$SEQ_CORE" --wal-core "$WAL_CORE" "$@" 2>&1 | tee "$EVIDENCE/$label.log"
}
run_drill held
```

|后续命令|这轮回答的问题|
|---|---|
|`run_drill continuous --continuous-observer --phase-timing`|观察者持续读取，分别测保存快照、启动与追赶、交权期间的回报。使用这轮分析客户可见间隔。|
|`run_drill restart --restart-admin`|在备机替换进度已落盘时终止管理服务，验证旧主继续发回报；重启管理服务后用原操作编号续办。|
|`run_drill cancel --cancel-blocked-drain`|暂缓订阅必达成交流，让交接停在 drain；取消两次后仍是原主、原 epoch，恢复订阅后完成后续切换。用原编号查询，确认临时订阅关闭且原主继续接单。|

默认的 `held` 轮故意暂停观察者，直至两个旧 worker 都已退出才继续读，用于发现跨 publication 交接的遗漏与重复。它打印的最大回报间隔包含人为停读时间。各轮的 `elapsed_ms` 是整个管理操作耗时；业务停顿要看持续读取那轮。不要将 `--phase-timing` 和取消或重启注入组合使用。

### 验证 DevOps 的一键入口

运维交付的两条命令为 `matcher-ops switch --id CHG-1234` 和 `matcher-ops upgrade v2.4.1 --id CHG-1235`。发布件、共用 WAL、两槽快照目录、控制目录、品种和端口的配置样例见 [pair.example.json](../../ops/matcher/pair.example.json)。值班步骤与结果解释见 [matcher-hot-switch-upgrade.md](matcher-hot-switch-upgrade.md)。脚本在 [matcher_ops.py](../../scripts/matcher_ops.py)，HTTP 管理状态机在 [matcher_admin.py](../../scripts/matcher_admin.py)。

CLI 或管理接口有改动时，在第 2 节构建后，从第 3 节的同一 Bash 会话运行：

```bash
(cd "$NEW_TREE" && python3 -m unittest discover -s scripts -p 'test_matcher*.py')
run_drill operator --operator-cli --continuous-observer
```

这轮由演练创建独立的 pair 配置、版本路径和回环端口。它从 CLI 做 A→B、B→A，再一键升级两个 worker，每次重复同一编号验证幂等。核对每个命令的退出码、逐品种结果、撮合 PASS 和旧主预读核查摘要，接着核对本指南第 4 节的外部订单与成交流。报告中分别记录“CLI 撮合验收”和“外部观察者验收”。故障场景重点验证重复编号参数冲突、后来再次切换、主备身份不符、槽级 WAL 目录或历史号覆盖公用配置，以及 WAL 未到 cut 时均不会误报成功。

## 4. 如何签收

|必须取得的证据|从哪里核实|
|---|---|
|双向角色交接|日志依次出现 `promote-b`、`demote-b` 的 cut。脚本逐次检查新主为唯一主、新主继续定序、备机追平，并以相同请求重试确认操作幂等。|
|两槽真正完成升级|`upgrade-both` 成功后，脚本逐槽核对旧 PID 正常退出、新 PID 已变、`/proc/<pid>/exe` 指向指定替换文件，两端报告 v2，各有 SBE 快照，最终 b 为主、a 为备。|
|旧进程的停机结果|两个被替换进程的真实退出码须各为 0，并核对操作记录的两个 `stop_verified=true`。在独立故障演练中使一个旧槽在停止时异常退出；确认 HTTP 返回失败、记录 `failed_stop`、再次提交原编号仍失败，并检查当前主机仍接单。管理器重启的演练需使用支持停机回执的旧槽，另做一轮从无回执旧版升级以验证退出码兼容路径。|
|业务结果跨交接完整|观察者按两条私有流分别核对连续序号、委托身份和回报类型，逐笔检查成交流与私有成交配对。跨 OMS 的 300,000 lots 挂单在升级前后各成交 100,000 lots，最后由原 OMS 撤掉余下 100,000 lots。日志须有 `cross-OMS maker` 和 `contiguous updates`。|
|输入、主备进度、磁盘记录一致|用两路实际发单对数 a、b 计算预期末序号 `2 × (a + b) + 4`。脚本断言两槽执行到此位置且新主 WAL 耐久位置一致，再用本轮两份二进制各执行 `verify-input-wal`，核对 `last_sequence`。|
|异常流程确实触发|取消轮须出现 `cancelled held primary at`；控制方重启轮须出现 `HTTP restart at` 并报告旧主输出计数增加。未命中注入点视作该场景未通过。|
|切点预读核查|三个操作均查询 `/operations/<id>/reconciliation`，核对 `status=complete`、`counts.missed=0`。若当次候选为空，该轮只覆盖空集合；覆盖预读撤单需记录非空旧主样本、相同 publication/session/end 的新主序号、请求类型及双方业务回报。缺证据或报告仍 pending 时单列未验证。|

报告每轮的版本与 SHA、参数、退出码、三个 cut、两路回报数、成交数、WAL 末序号、失败或跳过项。做性能对比时，用 `/proc/<pid>/task/<tid>/status` 核验 match、seq 和 WAL 线程切换前后的实际亲和掩码，另给 driver 和探针分核，记录负载及实发率。按 main 与双进程分支相同单合约负载、亲和性、数据、完成率，交替测量吞吐和 p50/p99/p99.9。历史三进程结果保留原拓扑标签。性能口径见 [baseline.md](../perf/baseline.md)。

## 5. 失败与清理

保留第一处失败、脚本输出的各进程日志尾部和原始退出码。若 `tee` 写出了文件而断言失败，本轮仍失败。先按所处阶段检查：启动阶段看驱动、PG 迁移、会话和快照初态；交权阶段看 mandatory output、两端 cut 和当前 epoch；观察者失败时记录具体流、业务 ID 和首个缺失或重复序号。旧主释放前强停、释放后立即退出、缺 H 内复制帧、非空预读撤单以及真实 OMS 财务对账均须分别标记已实测或未验证；控制模拟端测得的结果单独列出。不得跳过断言、改变期望订单数或延长超时来取得通过。

脚本正常或异常退出时通过 ExitStack 删除本轮 Docker 容器、终止子进程，并按本轮控制目录标识清理替换进程。核实 `$BUILD/tmp` 下没有残留的 `matcher-roll-*`，无进程使用本轮二进制或控制目录。若测试进程被外部强杀，按本轮 PID、容器 ID 和路径核实归属后再清理。共享机器上不得按进程名批量 kill 或清除共享 Aeron 目录。所有轮次结束后，仅删除本次 mktemp 创建的 BUILD，交付 EVIDENCE 中经检查、已移除连接凭据的日志。

脚本入口为 [matcher_upgrade.py](../../test-suite/matcher_upgrade.py)，业务断言在 [matcher_upgrade_probe.rs](../../test-suite/examples/matcher_upgrade_probe.rs)，控制状态机单测在 [test_matcher_admin.py](../../scripts/test_matcher_admin.py)。
