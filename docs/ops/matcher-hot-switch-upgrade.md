# 撮合值班手册：计划热切换与滚动热升级

**目录版本要求**　两槽和替换进程都要使用同一份 `CATALOG_CONFIG` 交易 JSON，写在 `ops/matcher/pair.example.json` 的 environment 下。核对两个槽的 `approved` 与 `authority.json` 一致，`catalog` 是已应用版本。授权切换时要能连接 lightning-data 的内网 gRPC。失败后保留现有操作号，恢复服务后再续做。禁止用不识别目录拒单标记的旧版本回放新 WAL 或接管。旧版升级至支持该协议的首版需要单独迁移历史和授权，不能混用新旧进程做热切换。


适用于 Linux 同机部署的两个撮合进程 a/b 和本机管理服务。以下命令在撮合主机用 Bash、curl、jq 执行。切换范围是管理配置里的**全部 symbol**。OMS 保持现有下单和回报订阅。主撮合订阅同一组 OMS 流、定序并持有业务输出权。Aeron Media Driver 全程保持运行。整机故障或无法证明旧主已交权时，保留证据并暂停升主。

## 值班默认操作：一条命令完成并验收

在撮合主机用运行撮合服务的账号操作。将仓库的 `scripts/` 加入 PATH（或直接执行 `./scripts/matcher-ops`）。首次部署从 [pair.example.json](../../ops/matcher/pair.example.json) 填好 `/etc/matcher/pair.json`，管理服务和 CLI 读取同一文件。运行 `python3 scripts/matcher_admin.py /etc/matcher/pair.json` 提供本机 HTTP 服务。已有管理服务须部署支持 `GET /pair` 的版本。版本映射在服务启动时载入，新增映射后在无待办操作时重启管理服务。两槽保持运行。

更新管理服务前，先用原控制端完成已有待办操作。新撮合在全部承载合约排空 WAL、完成停止快照并结束审计线程后才写本次停机回执。管理端在两槽各自的替换记录中保存 `stop_verified=true` 后才认可旧进程正常退出；若能取得退出码，还要求为零。旧版撮合可凭内核返回的真实退出码验收。在当前内核不能读取非子进程退出码且该旧槽也不是管理端子进程时，管理端会在发 SIGINT 前报错并保留正在运行的备机。此种部署首次转换需用能取得退出码的进程管理器在受控窗口完成。新版 CLI 可查询旧操作，但缺少停机确认的旧 `done` 无法取得本次验收标准的 PASS。

配置中的 `versions` 指向预置的可执行发布件；提前按发布流程核验校验和。示例的 `v2.4.1` 放在 `/opt/matcher/releases/v2.4.1/exchange-engine`。`environment.MATCHER_WAL_DIR` 是两槽共用的 WAL 目录；`workers.a/b.MATCHER_DR_DIR` 是各槽独立的快照目录；`control_dir` 存放控制 socket、发布权和操作记录，由运行账号持有、权限 0700。将品种、历史号、驱动目录、绑核改为实际部署值；替换进程所需的数据库等环境由管理服务继承。首次 POST 前，CLI 核对运行配置、目录、所有品种的主备与 epoch。

示例中 A/B 的撮合线程分别绑 CPU 8/2，当前主槽的定序线程绑 CPU 12，WAL 追加和同步线程绑 CPU 14。两槽配置相同的 `ENGINE_SEQUENCE_CORES`，交权后由新主使用该核。按本实例承载的合约顺序配置核列表。按实际 CPU 拓扑避开同一物理核的兄弟线程。启动 C Media Driver 时设置 `AERON_TERM_BUFFER_SPARSE_FILE=false`，启动所有 Aeron 客户端时设置 `AERON_CLIENT_PRE_TOUCH_MAPPED_MEMORY=true`。

多个撮合实例共用驱动时，所有 OMS 和撮合进程的 `SYMBOLS` 均填写同一份全量合约目录。例如 `SYMBOLS=BTC_USDT,ETH_USDT` 对应 BTC 的输入流 10000 和 ETH 的 10001。每套主备使用独立的控制、WAL 和快照目录。BTC 两槽另设 `MATCHER_SYMBOLS=BTC_USDT`，ETH 两槽设 `MATCHER_SYMBOLS=ETH_USDT`。每套管理配置的 `symbols` 只列本套承载的合约，`environment` 里同时填写全量 `SYMBOLS` 和本套 `MATCHER_SYMBOLS`，使升级替换的进程使用同一目录。开放流量前对照两套状态的 `orders_stream`，每套两槽须一致，两合约分别为 10000、10001。

现有部署省略 `MATCHER_SYMBOLS` 时延续旧映射。只配置 ETH 的旧部署使用 10000。将 BTC 加入全量目录会把 ETH 改为 10001，已有 ETH WAL 与快照应按原流号恢复。这种重编号需要单独的历史迁移；滚动切换时须保持已有合约的流号。独立承载合约前，两槽的软件均须支持 `MATCHER_SYMBOLS`。

首次启用多合约前，先替换所有旧版 PG writer，再更新 OMS，最后更新撮合并启用双合约流量。PG writer、OMS 和撮合启动时均可能自动执行 [045_matching_events_symbol_identity.sql](../../migrations/045_matching_events_symbol_identity.sql)。旧版 writer 的写入语句依赖旧主键。首次迁移安排独立维护窗口。若现场没有已经验证可供 writer 重放的完整持久化输入，先暂停接单及其他产生持久化事件的业务入口，等待在途请求完成。逐个记录生产者最后发送的持久化序号，等待 PG writer 排空队列，按生产者和写入 lane 核对 `persist_checkpoints` 与已发记录，核对委托及回报行数。确认全部已落库后停止旧 writer，再启动新版 writer 执行迁移。确认 writer 已连接全部持久化输入，迁移版本已登记、旧水位保留后恢复入口，核对首批新事件入库。任何生产者缺少可核对水位或排空证据时保留旧 writer 并暂停迁移。后续日常撮合滚动升级沿用已升级的 writer。已有大量事件的数据库可提前运行以下 SQL 在线建索引，使迁移只需短暂独占表锁来切换主键。旧数据原样保留，曾因旧主键冲突而缺失的事件须按历史日志对账。

```sql
CREATE UNIQUE INDEX CONCURRENTLY IF NOT EXISTS matching_events_symbol_identity
ON matching_events (symbol, response_stream_id, sequence);
```

新版 OMS 按撮合回报携带的稳定合约编号独立跟踪 epoch 和序号。旧撮合的回报没有编号，OMS 只配置一个合约时可归入该合约。多合约环境下，旧回报只共用一个旧版序号游标，直到各撮合都升级才具备逐合约隔离。核对私有回报和公共成交记录时，按 `symbol, response_stream_id, sequence` 定位。

### 核验进程与线程的 CPU 掩码

给普通线程预留 housekeeping CPU。部署时分两层配置。服务的 cgroup cpuset 须同时允许本服务的专用业务核和 housekeeping 核；初始 a/b 进程及管理服务的默认线程亲和掩码只包含 housekeeping 核。撮合、活动定序与 WAL 线程再按配置自行绑定。替换进程由管理服务启动并继承其掩码，因此首次启动和升级后的新 PID 都要检查。Linux 88 的对照实验让普通线程与 PostgreSQL 共用 CPU 30–31，生产应按管理线程、数据库和后台 I/O 的实际负载留出余量。

在 cgroup v2 主机上，对管理服务、a 和 b 的 PID 分别执行以下只读检查。先确认实际 cgroup 上限，再核对进程主线程和每个业务线程。输出中的 `PSR` 仅用于观察，生效的允许范围以 `taskset` 和 `Cpus_allowed_list` 为准。

```bash
pid=${PID:?设置要核查的进程 PID}
cg=$(awk -F: '$1=="0" {print $3}' "/proc/$pid/cgroup")
cat "/sys/fs/cgroup${cg%/}/cpuset.cpus.effective"
taskset -pc "$pid"
ps -T -p "$pid" -o tid,psr,comm
for t in /proc/"$pid"/task/*; do
  printf '%s %s ' "${t##*/}" "$(cat "$t/comm")"
  awk '/^Cpus_allowed_list:/ {print $2}' "$t/status"
done
```

`matcher-admin` 和备用 `seq-*` 应使用 housekeeping 掩码；当前主槽的 `seq-*` 应使用定序核，`match-*` 使用各槽撮合核，`matcher-wal` 和 `matcher-wal-syn` 使用 WAL 核。交权后再查两槽，确认定序核已经随主权转移。对于由管理服务启动的新进程，重复检查新 PID 及其中的 `matcher-admin`。

### 首次部署与历史迁移

1. 在同一 Aeron 驱动、同一 WAL 历史上配置两个 `exchange-engine`。两槽设置相同的 `SYMBOLS`、`MATCHER_CONTROL_DIR`、`MATCHER_WAL_DIR`、`MATCHER_WAL_HISTORY`、IPC 配置及回报流数量。每个槽设置自己的 `MATCHER_ROLE=a` 或 `b`、`MATCHER_DR_DIR`、`ENGINE_MATCH_CORES` 和 `MATCHER_VERSION`。首次部署还需能读取已迁移的数据库和合约策略。
2. 仅对**全新历史**，先单独启动 a 并设置 `MATCHER_INIT_HISTORY=1`。确认所有品种都写好了初始快照和零序号 WAL，再启动 b。b 和随后重启的任何进程均移除此初始化变量。配置文件供管理服务替换进程使用；首次启动由部署工具给两个进程传入上述环境。
3. 启动管理服务。检查所有品种的两槽均为 `primary=false`、`accepting=false`、`seq=0` 且历史相符。使用唯一编号向 `POST /bootstrap` 提交 `{"id":"initial-1","slot":"a","epoch":0}`。读取 `GET /status` 确认 a 在 epoch 1 接单后再开放业务流量。
4. 已有三进程部署转换到新拓扑须另行安排受控迁移窗口。保留当前运行文件、控制目录、快照和完整 WAL，记录旧主、历史号、耐久末序号及外部回报。先在隔离副本验证恢复与对账。当前 bootstrap 仅接受零序号无主的 pair；已有非零历史须有经过验证的恢复及授权流程才可迁移。不得删除现有授权、覆盖历史、并行运行两套写者或把旧 ingress 发布件当作滚动升级的起始版本。

两条命令**按变更目的任选一条**，将编号、版本替换为现场值：

```bash
matcher-ops switch --id CHG-1234
matcher-ops upgrade v2.4.1 --id CHG-1235
```

非默认配置在子命令前指定，例如 `matcher-ops --config /etc/matcher/pair-east.json switch --id CHG-1236`。升级包含备机快照、替换、快照及 WAL 恢复、追平、交权、再升级原主机。每次新的变更用新编号；操作仍可续办且命令超时、断线或验收未完成时，**重跑原命令，保留同一编号**。CLI 使用保存的目标和 epoch；已完成的操作只复核当前状态，后来又切换过则报告当前状态与旧记录不符。

**如何读结果**：逐品种查看新主、epoch、交接点 cut、两槽执行位置和 WAL 耐久位置。只有全部品种通过，且升级时两个进程实际运行的文件均匹配发布件，才打印 `PASS 撮合验收通过` 并退出 0。非零退出时保留输出与编号，按管理阶段处理；看到“控制操作已完成”说明交权已经完成，随后报 WAL 未到 cut 只表示耐久验收待定。CLI 另列外部 OMS 验证范围、旧主已预读请求核查状态和查询命令。业务签收按下文的 OMS 回报检查办理。以下 HTTP 步骤供排障及核查细节使用。

## 1. 开始前

1. 登录目标机器，核对变更单、主机、端口和完整品种列表。确认正在运行的管理服务使用预期的 pair 配置。检查本次操作期间没有其他发布任务或进程守护程序自行替换 a/b。
2. 记录当前角色、epoch、双方版本和业务回报位置。以下命令保存原始状态，每次变更用一个新目录。在同一 shell 执行后续步骤。

   ```bash
   API=http://127.0.0.1:9061
   RUN=$(mktemp -d)
   echo "操作记录目录 $RUN"
   curl -fsS "$API/status" -o "$RUN/before.json" && jq . "$RUN/before.json"
   ```

3. 对**每个 symbol** 检查：只有同一槽 `primary=true` 且 `accepting=true`，另一槽两项均为 false，所有品种使用同一主机 epoch。两槽 `history` 相同，a/b 的 `publications` 相同。连续采样，确认有来单时两端 `seq` 和主机 `durable` 都能推进，没有持续扩大的积压。持续有流量时采样位置可以不同。任何品种角色矛盾、接口不可达或历史不符时，先查原因。
4. 仅升级时：把新二进制部署到独立版本路径，核对发布件校验和、执行权限及新旧版本快照/WAL 兼容性。确认运行中管理服务的 `versions` 已映射到这份文件；配置文件在启动时加载。核对两槽独立快照目录、共同 WAL、剩余磁盘空间。直至验收完成，保留版本文件、快照、WAL 和控制目录。
5. 以下命令从刚才核对的状态取值。操作编号须唯一，限 1–64 位英文字母、数字、下划线和连字符。保留 `$RUN`、编号和请求文件供交班或断线续办。

   ```bash
   OLD=$(jq -er 'first(.[]) | to_entries | map(select(.value.primary == true and .value.accepting == true)) | select(length == 1) | .[0].key' "$RUN/before.json")
   EPOCH=$(jq -er --arg old "$OLD" 'first(.[])[$old].epoch | numbers' "$RUN/before.json")
   case "$OLD" in a) TARGET=b ;; b) TARGET=a ;; *) echo '无法确定主机';; esac
   printf '旧主=%s 接任槽=%s 当前epoch=%s\n' "$OLD" "$TARGET" "$EPOCH"
   ```

## 2. 选择一种操作

**仅切换角色**时执行下面一组。把当前备机指定为 master，一次请求同时完成旧主降级与备机提升。将示例编号换成本次变更编号。

```bash
OP=change-12345-switch
ACTION=role
jq -n --arg id "$OP" --arg slot "$TARGET" --argjson epoch "$EPOCH" \
  '{id:$id,slot:$slot,role:"master",epoch:$epoch}' > "$RUN/request.json"
```

**滚动升级两个撮合进程**时执行下面一组。将编号和版本名替换为实际值。`slot` 填当前备机。服务先为该槽保存快照、停进程、启动新版、从快照和 WAL 追平，再切换主备；随后以同一版本替换原主机并恢复为备机。不要另发切换命令。

```bash
OP=change-12345-upgrade
ACTION=upgrade
VERSION=v2
jq -n --arg id "$OP" --arg slot "$TARGET" --arg version "$VERSION" --argjson epoch "$EPOCH" \
  '{id:$id,slot:$slot,version:$version,epoch:$epoch}' > "$RUN/request.json"
```

**提交所选请求**。先核对打印的接口、槽位、epoch 和版本。POST 会等待执行结果。若客户端断开或返回错误，从第 4 节查询进度。

```bash
echo "$API/$ACTION"
cat "$RUN/request.json"
curl -sS -H 'Content-Type: application/json' --data-binary @"$RUN/request.json" \
  "$API/$ACTION" -o "$RUN/reply.json" -w 'HTTP %{http_code}\n'
cat "$RUN/reply.json"
```

## 3. 验收

重新查询操作和实时状态。以下两个检查均须输出 `true` 且退出码为 0；缺字段、请求失败或结果不符均应暂停签收。

```bash
curl -fsS "$API/operations/$OP" -o "$RUN/op.json" &&
curl -fsS "$API/status" -o "$RUN/after.json" &&
jq -e --slurpfile req "$RUN/request.json" --arg action "$ACTION" '
  .phase == "done" and .request == ($req[0] + {action:$action}) and .target == .request.slot
  and (if $action == "upgrade" then
    .workers.a.phase == "ready" and .workers.b.phase == "ready" else true end)
' "$RUN/op.json" &&
jq -e --slurpfile op "$RUN/op.json" --slurpfile before "$RUN/before.json" '
  $op[0] as $o | $o.target as $t | $o.old as $p | ($o.request.epoch + 1) as $e |
  (($o.symbols|type) == "array" and ($o.symbols|length) > 0) and (keys == ($o.symbols|sort)) and (keys == ($before[0]|keys)) and
  all(to_entries[]; .key as $s | .value as $v | $o.cuts[$s] as $cut |
    ($cut|type) == "number" and $v[$t].accepting == true and $v[$p].accepting == false
    and $v[$t].primary == true and $v[$t].epoch == $e and $v[$p].primary == false
    and ($o.new_pids[$s]|type) == "number" and $v[$t].pid == $o.new_pids[$s]
    and ($v[$t].history|type) == "number" and $v[$t].history == $before[0][$s][$p].history
    and $v[$p].history == $v[$t].history and ($v[$t].durable|type) == "number" and $v[$t].durable >= $cut
    and ($v[$t].seq|type) == "number" and ($v[$p].seq|type) == "number"
    and $v[$t].seq >= $cut and $v[$p].seq >= $cut
    and (if $o.request.action == "upgrade" then
      $v.a.version == $o.request.version and $v.b.version == $o.request.version else true end))
' "$RUN/after.json"
```

**业务验收**：查看原 OMS 订阅上的真实流量。按品种、回报流及其业务序号检查交接前后连续、没有缺号或重复；抽查跨边界的委托和撤单，若有成交，按成交号核对双方委托及成交数量。确认业务继续时新主和备机的处理位置在推进，回报延迟和积压回落到本机正常水平。交接时旧主暂停定序，回报间隔可能变长。没有业务流量时记录“角色验收完成，业务回报待验证”，在下一笔真实业务或获准的测试流量后补验。将操作编号、前后状态、操作结果和对账区间附入变更单。

### WAL 分段与保留

WAL 按段滚动：第一段是 `<流号>.wal`，之后是 `<流号>.wal.<首序号>`，每段自带头和位置文件。段满（`MATCHER_WAL_SEGMENT_BYTES`，默认 1 GiB）后，写入方等当前段全部落盘再开新段，所以段内记录总是完整的。备机每次存快照后，删除只含已被最老保留快照覆盖的旧段，最新段永不删；没有可用快照就不删。`repair-input-wal`、`verify-input-wal` 的路径参数仍填基础路径。

**不可回退点：** 一旦发生过滚动，旧版本（只认单文件）只能读到第一段，不能回退到分段前的版本；备机需要的最早序号被删后也不能从更早的快照恢复。

### 主撮合崩溃后接管（同机备机提升）

只用于主撮合进程已经死亡或已被隔离的情形，计划内切换仍用 `/upgrade`、`/role`。确认旧主已停后：

```bash
curl -X POST 127.0.0.1:9061/takeover -d '{"id":"tk-1","epoch":<当前 authority.json 的 epoch>,"slot":"<备机 a 或 b>","old_isolated":true}'
```

流程：确认旧主不再应答且写锁可取 → 备机补订阅 OMS 输入 → 备机把已执行、而旧主 WAL 写线程还没落盘的帧补写进 WAL（先截掉残尾）→ authority epoch+1 → 提升并放开输入。备机内存环（`MATCHER_TAKEOVER_BUFFER_BYTES`，默认 32 MiB，约 37 万帧/币对）装不下缺口，或备机落后于 WAL 文件时，命令失败且不改文件，修好后用同一个 id 重试。旧主已收到但未转给备机的 OMS 命令会丢，用户重新撤单或下单即可。

### 掉电后修复 WAL 尾部

掉电或内核崩溃后，WAL 文件尾可能有写了一半的记录或补零的区域，`verify-input-wal` 和恢复会因此报错。只有**两个撮合进程都已停止**（没有任何进程持有该币对的 WAL 写锁）时才能修复。先只看报告：

```bash
exchange-engine repair-input-wal /path/10000.wal BTC_USDT 731
# last_sequence=… durable_sequence=… kept_bytes=… discarded_bytes=… applied=false
```

确认丢弃的字节数合理（通常只有几十字节到几个批次）后，加 `--apply` 截断。规则：位置文件记录的耐久序号之前必须完好，否则拒绝并保持文件不变，说明已确认耐久的数据损坏，需要人工处理；耐久位置之后完整且连续的记录保留，第一条残缺或损坏的记录起全部丢弃。没有位置文件的老格式 WAL 会被拒绝。写锁被占用时命令直接失败，不会动文件。被丢弃的尾部对应已回报但未落盘的窗口，按方案 B 由 OMS 对账收口。

### 查询切点预读委托

备机先订阅相同 OMS 流，旧主在 H 停止定序。只有旧主排空必达回报、WAL 连续持久到 H、备机已执行到 H 且逐个 publication 覆盖输入边界后才能交权。新主先取得锁和 WAL 续写权，最后开放接单。异步核查范围为旧主切点已预读但尚未定序的请求。

```bash
matcher-ops report --id "$OP"
matcher-ops report --id "$OP" --order-id 12345
curl -fsS "$API/operations/$OP/reconciliation?order_id=12345" | jq .
```

按单查询的 `requests[].raw_sbe` 保存十六进制的 OMS 请求（标准 SBE 消息头和完整业务体）。旧版本清单缺少载荷时返回 `null`。运维可据此核对原始下单参数或撤单目标。

核查结果按请求类型、来源会话和结束位置区分同一订单的下单与撤单。`pending` 表示证据尚不完整，`admitted` 有新主定序位置，`missed` 有同一来源后续完整覆盖证据。查阅 `counts`、各品种 `status`、`missed_requests`；按订单查询时逐条查看 `requests`。缺少清单、证据无效或阶段仍未完成时，保留记录待查。核查服务只读证据；禁止按报告自动补单。

## 4. 超时、中断或错误

| 现场情况 | 值班动作 |
|---|---|
| HTTP 断开、超时、409 或管理服务重启 | 先查 `GET /operations/<原编号>`。若已 done，做第 3 节验收。若仍在推进，等待；确认原执行已中断且原因已处理后，用原接口和保存的原请求完整重发。若查不到记录，核对主机、编号、控制目录、当前角色和 epoch，再决定是否原样重试。 |
| prepare、hold、drain 阶段决定放弃交接 | 旧主须仍健康且持原 epoch。hold/drain 可用下方 cancel 请求中止等待。prepare 仅在原执行已中断且仍停在该阶段时可取消；活动中的 prepare 持锁，取消请求可能一直等到交权完成后返回 409。遇到 409，立即用原编号查实际阶段。若已进入 cancelling，继续同一取消请求。确认 phase=cancelled，各品种仍由旧主接单、epoch 未变、回报恢复。升级在 prepare 期间可能已替换目标备机；另查其版本与运行状态。 |
| demote、grant、promote、release、replace_old | 交权已开始，禁止人工取消，只能按原编号续办。若旧主在关闭 WAL 前明确拒绝输入覆盖，且管理服务确认所有品种仍持有原操作、原 PID、原 epoch 和 H 对应的可恢复写者，则自动取消，查看原编号确认结果。replace_old 表示新主已接管，但原主升级尚未完成。此时新主继续服务，修复原主替换问题后再验收。 |
| stale expected epoch、resume pending、history/publication 不符、快照/WAL 异常，或旧主失联且未确认交权 | 核对实际角色及未完成操作；保存状态、操作记录和 worker 日志并升级处理。禁止用新编号绕过待办、强制升主、删除控制文件或用 bootstrap 重置权限。 |
| `failed_stop` | 从 `GET /operations/<id>` 读取 `failed_slot`、`stop_error` 和槽位退出码（若可取得）。同编号的失败结果保留。先确认现任主机仍在原授权下接单；保留快照、WAL、旧进程日志及该操作记录。查明异常后，按故障槽原来的 `MATCHER_ROLE`、快照目录和共享 WAL 恢复一个静默备机，移除 `MATCHER_INIT_HISTORY`。核对其 PID、版本、`primary=false`、`accepting=false`，并确认其 `seq` 追过核查开始时记录的主机序号，再使用新编号操作。 |
| 已完成后需要切回 | 重新从第 1 节读取状态，用新编号、新 epoch 发起反向角色切换。升级完成后 a/b 都是新版，反向切换只改变主机，不会回退软件版本。 |

旧主在 demote 返回前失联时，管理服务只接受与原操作、PID、历史、epoch、H、深度序号匹配的落盘交权回执，并核对写权锁和 WAL 锁均已释放。证明不足时保持停单；不手工修改操作记录或授权。

查询进度（另一终端请填实际端口与原编号）：

```bash
curl -fsS "$API/operations/$OP" | jq '{phase,old,target,cuts,workers}'
```

仅在上表允许取消时运行：

```bash
matcher-ops cancel --id "$OP"
```

升级时备机停进程的短时间内，聚合的 `GET /status` 可能返回 409；此时使用操作进度接口。替换进程的日志位于配置的 `control_dir/a.log` 和 `control_dir/b.log`。控制方只在确认旧主交权后授权新主，现场不要手动启动第二个发布者。交接设计见 [双进程交接计划](../superpowers/plans/2026-12-09-matcher-two-process-handoff.md)，接口实现见 [matcher_admin.py](../../scripts/matcher_admin.py)。
