# Agent 指南：验证撮合主备切换和滚动升级

接到“验证主备切换、热升级、快照/WAL 恢复”的任务时，从仓库根目录执行本指南。目标是在持续来单的情况下，用独立订阅者核对切换前后的每笔业务输出，并确认两个旧进程已被指定版本替换。线上值班操作使用 [matcher-hot-switch-upgrade.md](matcher-hot-switch-upgrade.md)。

## 1. 先确定这次要验证哪两个版本

- **v1** 取实际待升级版本，**v2** 取拟发布提交。记录两者的 Git SHA、是否有未提交补丁，以及 Aeron wrapper 版本。两版都要支持固定入口和 a/b 角色协议。把同一构建复制为两个文件只能验证进程替换，报告中不能据此宣称跨版本兼容。
- **入口版本单独选择**。常规升级保持当前部署的 ingress 不动，旧 a/b 升级到 v2。入口命令编码或 WAL 格式有变化时，再跑一轮“v2 入口＋v1 初始 a/b → v2 a/b”，验证旧进程能读新入口写出的 WAL。分别记录运行拓扑。
- **验收边界**。仓库演练使用真实 Linux Aeron IPC、一个固定入口、两个可替换 worker、两个模拟 OMS 的独立发单进程和一个外部回报观察者，品种为 BTC_USDT。PG writer 完成迁移后即退出。真实 OMS、网关、资金落库、UDP 跨机和主机宕机接管需各自的测试证据。

## 2. 准备 Linux 88 和测试二进制

在测试机上操作。确认 Docker 可用、本机已有 `postgres:16`、原生 C Media Driver 可执行、两个 Rust 源码目录均能解析 Cargo 的相邻路径依赖 `../aeron-wrapper`。用 `lscpu -e=CPU,CORE,SOCKET` 核对物理核并检查其他任务的绑核。选三个空闲且不互为 SMT 兄弟的核，顺序为 **ingress、a、b**。若场上有 OMS、网关或其他压测，优先错开运行。演练不连接线上控制端口、数据库或 Aeron 目录。

以下 Bash 命令中，先设置 `OLD_TREE`、`NEW_TREE` 为两个源码目录的绝对路径，`CORES` 为已核实的三个逻辑 CPU 编号。命令使用私有构建目录，避免覆盖运行中的共享 release。证据目录保留给发起人。

```bash
set -euo pipefail
: "${OLD_TREE:?设置旧版目录}" "${NEW_TREE:?设置新版目录}" "${CORES:?设置 ingress,a,b 的 CPU}"
EVIDENCE=$(mktemp -d "$HOME/matcher-drill-evidence.XXXXXX")
BUILD=$(mktemp -d "$HOME/matcher-drill-build.XXXXXX")
mkdir -m 700 "$BUILD/tmp"
export TMPDIR="$BUILD/tmp" PYTHONDONTWRITEBYTECODE=1
unset PYTHONOPTIMIZE
DRIVER=$(realpath "$(command -v aeronmd)")
docker image inspect postgres:16 --format '{{.Id}}' > "$EVIDENCE/pg-image.txt"
lscpu -e=CPU,CORE,SOCKET > "$EVIDENCE/cpus.txt"
printf 'cores=%s\n' "$CORES" >> "$EVIDENCE/cpus.txt"
for tree in "$OLD_TREE" "$NEW_TREE"; do
  git -C "$tree" rev-parse HEAD
  git -C "$tree" status --short --untracked-files=no
  git -C "$tree/../aeron-wrapper" rev-parse HEAD
done > "$EVIDENCE/revisions.txt"
(cd "$NEW_TREE" && python3 -m unittest discover -s scripts -p test_matcher_admin.py)
(cd "$NEW_TREE" && CARGO_TARGET_DIR="$BUILD/new" cargo test --locked --release -p lightning-matching-core -p lightning-transport --lib)
(cd "$NEW_TREE" && CARGO_TARGET_DIR="$BUILD/new" cargo test --locked --release -p lightning-matching-engine --bin exchange-engine -- --skip pg_seed_)
(cd "$OLD_TREE" && CARGO_TARGET_DIR="$BUILD/old" cargo build --locked --release --bin exchange-engine)
(cd "$NEW_TREE" && CARGO_TARGET_DIR="$BUILD/new" cargo build --locked --release --bin exchange-engine --bin pg-writer --example matcher_upgrade_probe)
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
  local label=$1 ingress=$2
  shift 2
  python3 -u "$NEW_TREE/test-suite/matcher_upgrade.py" \
    --engine "$OLD" --replacement "$NEW" --ingress "$ingress" \
    --pg-writer "$WRITER" --driver "$DRIVER" --probe "$PROBE" \
    --cores "$CORES" "$@" 2>&1 | tee "$EVIDENCE/$label.log"
}
run_drill held "$OLD"
```

|后续命令|这轮回答的问题|
|---|---|
|`run_drill continuous "$OLD" --continuous-observer --phase-timing`|观察者持续读取，分别测保存快照、启动与追赶、交权期间的回报。使用这轮分析客户可见间隔。|
|`run_drill restart "$OLD" --restart-admin`|在备机替换进度已落盘时终止管理服务，验证旧主继续发回报；重启管理服务后用原操作编号续办。|
|`run_drill cancel "$OLD" --cancel-blocked-drain`|暂缓订阅必达成交流，让交接停在 drain；取消两次后仍是原主、原 epoch，恢复订阅后完成后续切换。旧入口须支持 resume。|
|`run_drill mixed-wal "$NEW"`|入口编码或 WAL 兼容性有变更时运行。当前脚本会让新版入口和旧版 worker 的两个二进制分别读同一份完整 WAL。|

默认的 `held` 轮故意暂停观察者，直至两个旧 worker 都已退出才继续读，用于发现跨 publication 交接的遗漏与重复。它打印的最大回报间隔包含人为停读时间。各轮的 `elapsed_ms` 是整个管理操作耗时；业务停顿要看持续读取那轮。不要将 `--phase-timing` 和取消或重启注入组合使用。

### 验证 DevOps 的一键入口

运维交付的两条命令为 `matcher-ops switch --id CHG-1234` 和 `matcher-ops upgrade v2.4.1 --id CHG-1235`。发布件、共用 WAL、两槽快照目录、控制目录、品种和端口的配置样例见 [pair.example.json](../../ops/matcher/pair.example.json)。值班步骤与结果解释见 [matcher-hot-switch-upgrade.md](matcher-hot-switch-upgrade.md)。脚本在 [matcher_ops.py](../../scripts/matcher_ops.py)，HTTP 管理状态机在 [matcher_admin.py](../../scripts/matcher_admin.py)。

CLI 或管理接口有改动时，在第 2 节构建后，从第 3 节的同一 Bash 会话运行：

```bash
(cd "$NEW_TREE" && python3 -m unittest discover -s scripts -p 'test_matcher*.py')
run_drill operator "$OLD" --operator-cli --continuous-observer
```

这轮由演练创建独立的 pair 配置、版本路径和回环端口。它从 CLI 做 A→B、B→A，再一键升级两个 worker，每次重复同一编号验证幂等。核对每个命令的退出码、逐品种结果和末行 PASS，接着核对本指南第 4 节的外部订单与成交流。报告中分别记录“CLI 撮合验收”和“外部观察者验收”。故障场景重点验证重复编号参数冲突、后来再次切换、主备身份不符、槽级 WAL 目录或历史号覆盖公用配置，以及 WAL 未到 cut 时均不会误报成功。

## 4. 如何签收

|必须取得的证据|从哪里核实|
|---|---|
|双向角色交接|日志依次出现 `promote-b`、`demote-b` 的 cut。脚本逐次检查新主为唯一主、入口序号继续推进，并以相同请求重试确认操作幂等。|
|两槽真正完成升级|`upgrade-both` 成功后，脚本逐槽核对旧 PID 正常退出、新 PID 已变、`/proc/<pid>/exe` 指向指定替换文件，两端报告 v2，各有 SBE 快照，最终 b 为主、a 为备。|
|业务结果跨交接完整|观察者按两条私有流分别核对连续序号、委托身份和回报类型，逐笔检查成交流与私有成交配对。跨 OMS 的 300,000 lots 挂单在升级前后各成交 100,000 lots，最后由原 OMS 撤掉余下 100,000 lots。日志须有 `cross-OMS maker` 和 `contiguous updates`。|
|输入、主备进度、磁盘记录一致|用两路实际发单对数 a、b 计算预期末序号 `2 × (a + b) + 4`。脚本断言 ingress 和两槽均到达此位置，停止入口后再从头执行 `verify-input-wal`，核对 `last_sequence`。常规轮默认只有旧版读取器；`mixed-wal` 才同时核对新旧读取器。|
|异常流程确实触发|取消轮须出现 `cancelled held ingress at`；控制方重启轮须出现 `HTTP restart at` 并报告旧主输出计数增加。未命中注入点视作该场景未通过。|

报告每轮的版本与 SHA、参数、退出码、三个 cut、两路回报数、成交数、WAL 末序号、失败或跳过项。功能演练的 `--cores` 仅为三个撮合业务线程设置绑核；做性能对比还须核对运行中的线程亲和掩码，把 driver、WAL、探针等独立分核，记录负载及实发率。性能口径见 [baseline.md](../perf/baseline.md)。

## 5. 失败与清理

保留第一处失败、脚本输出的各进程日志尾部和原始退出码。若 `tee` 写出了文件而断言失败，本轮仍失败。先按所处阶段检查：启动阶段看驱动、PG 迁移、会话和快照初态；交权阶段看 mandatory output、两端 cut 和当前 epoch；观察者失败时记录具体流、业务 ID 和首个缺失或重复序号。不得跳过断言、改变期望订单数或延长超时来取得通过。

脚本正常或异常退出时通过 ExitStack 删除本轮 Docker 容器、终止子进程，并按本轮控制目录标识清理替换进程。核实 `$BUILD/tmp` 下没有残留的 `matcher-roll-*`，无进程使用本轮二进制或控制目录。若测试进程被外部强杀，按本轮 PID、容器 ID 和路径核实归属后再清理。共享机器上不得按进程名批量 kill 或清除共享 Aeron 目录。所有轮次结束后，仅删除本次 mktemp 创建的 BUILD，交付 EVIDENCE 中经检查、已移除连接凭据的日志。

脚本入口为 [matcher_upgrade.py](../../test-suite/matcher_upgrade.py)，业务断言在 [matcher_upgrade_probe.rs](../../test-suite/examples/matcher_upgrade_probe.rs)，控制状态机单测在 [test_matcher_admin.py](../../scripts/test_matcher_admin.py)。
