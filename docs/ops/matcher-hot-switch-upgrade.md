# 撮合值班手册：计划热切换与滚动热升级

适用于 Linux 同机部署的固定入口 ingress、撮合进程 a/b 和本机管理服务。以下命令在撮合主机用 Bash、curl、jq 执行。切换范围是管理配置里的**全部 symbol**。OMS 保持现有下单和回报订阅。固定入口和 Aeron Media Driver 全程保持运行。旧主失联、整机故障或无法确认谁有发布权时，停止本流程，交由故障处置人员核对。

## 值班默认操作：一条命令完成并验收

在撮合主机用运行撮合服务的账号操作。将仓库的 `scripts/` 加入 PATH（或直接执行 `./scripts/matcher-ops`）。首次部署从 [pair.example.json](../../ops/matcher/pair.example.json) 填好 `/etc/matcher/pair.json`，管理服务和 CLI 读取同一文件。运行 `python3 scripts/matcher_admin.py /etc/matcher/pair.json` 提供本机 HTTP 服务。已有管理服务须部署支持 `GET /pair` 的版本。版本映射在服务启动时载入，新增映射后在无待办操作时重启管理服务。入口和撮合 worker 保持运行。

配置中的 `versions` 指向预置的可执行发布件；提前按发布流程核验校验和。示例的 `v2.4.1` 放在 `/opt/matcher/releases/v2.4.1/exchange-engine`。`environment.MATCHER_WAL_DIR` 是入口和两槽共用的 WAL 目录；`workers.a/b.MATCHER_DR_DIR` 是各槽独立的快照目录；`control_dir` 存放控制 socket、发布权和操作记录，由运行账号持有、权限 0700。将品种、历史号、驱动目录、绑核改为实际部署值；替换进程所需的数据库等环境由管理服务继承。首次 POST 前，CLI 核对运行配置、目录、所有品种的主备与 epoch。

两条命令**按变更目的任选一条**，将编号、版本替换为现场值：

```bash
matcher-ops switch --id CHG-1234
matcher-ops upgrade v2.4.1 --id CHG-1235
```

非默认配置在子命令前指定，例如 `matcher-ops --config /etc/matcher/pair-east.json switch --id CHG-1236`。升级包含备机快照、替换、快照及 WAL 恢复、追平、交权、再升级原主机。每次新的变更用新编号；命令超时、断线或验收未完成时，**重跑原命令，保留同一编号**。CLI 使用保存的目标和 epoch；已完成的操作只复核当前状态，后来又切换过则报告当前状态与旧记录不符。

**如何读结果**：逐品种查看新主、epoch、交接点 cut、两槽执行位置和 WAL 耐久位置。只有全部品种通过，且升级时两个进程实际运行的文件均匹配发布件，才打印 `PASS 撮合验收通过` 并退出 0。非零退出时保留输出与编号，按管理阶段处理；看到“控制操作已完成”说明交权已经完成，随后报 WAL 未到 cut 只表示耐久验收待定。CLI 末行单列“外部 OMS 客户回报：未验证”，业务签收仍按下文的 OMS 回报检查办理。以下 HTTP 步骤供排障及核查细节使用。

## 1. 开始前

1. 登录目标机器，核对变更单、主机、端口和完整品种列表。确认正在运行的管理服务使用预期的 pair 配置。检查本次操作期间没有其他发布任务或进程守护程序自行替换 a/b。
2. 记录当前角色、epoch、双方版本和业务回报位置。以下命令保存原始状态，每次变更用一个新目录。在同一 shell 执行后续步骤。

   ```bash
   API=http://127.0.0.1:9061
   RUN=$(mktemp -d)
   echo "操作记录目录 $RUN"
   curl -fsS "$API/status" -o "$RUN/before.json" && jq . "$RUN/before.json"
   ```

3. 对**每个 symbol** 检查：`ingress.active` 指向同一现任主机，只有该槽的 `primary=true`，其 `epoch` 等于 `ingress.epoch`，所有品种使用同一 epoch。三方 `history` 相同，a/b 的 `publications` 相同。连续采样，确认有来单时两端 `seq` 和入口 `durable` 都能推进，没有持续扩大的积压。持续有流量时采样位置可以不同。任何品种角色矛盾、接口不可达或历史不符时，先查原因。
4. 仅升级时：把新二进制部署到独立版本路径，核对发布件校验和、执行权限及新旧版本快照/WAL 兼容性。确认运行中管理服务的 `versions` 已映射到这份文件；配置文件在启动时加载。核对两槽独立快照目录、共同 WAL、剩余磁盘空间。直至验收完成，保留版本文件、快照、WAL 和控制目录。
5. 以下命令从刚才核对的状态取值。操作编号须唯一，限 1–64 位英文字母、数字、下划线和连字符。保留 `$RUN`、编号和请求文件供交班或断线续办。

   ```bash
   OLD=$(jq -er 'first(.[]).ingress.active | select(. == "a" or . == "b")' "$RUN/before.json")
   EPOCH=$(jq -er 'first(.[]).ingress.epoch | numbers' "$RUN/before.json")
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
    ($cut|type) == "number" and $v.ingress.active == $t and $v.ingress.epoch == $e
    and $v[$t].primary == true and $v[$t].epoch == $e and $v[$p].primary == false
    and ($o.new_pids[$s]|type) == "number" and $v[$t].pid == $o.new_pids[$s]
    and ($v.ingress.history|type) == "number" and $v.ingress.history == $before[0][$s].ingress.history
    and $v[$t].history == $v.ingress.history and $v[$p].history == $v.ingress.history
    and ($v[$t].seq|type) == "number" and ($v[$p].seq|type) == "number"
    and $v[$t].seq >= $cut and $v[$p].seq >= $cut
    and (if $o.request.action == "upgrade" then
      $v.a.version == $o.request.version and $v.b.version == $o.request.version else true end))
' "$RUN/after.json"
```

**业务验收**：查看原 OMS 订阅上的真实流量。按品种、回报流及其业务序号检查交接前后连续、没有缺号或重复；抽查跨边界的委托和撤单，若有成交，按成交号核对双方委托及成交数量。确认业务继续时新主和备机的处理位置在推进，回报延迟和积压回落到本机正常水平。交接时入口会短暂停止取单，回报间隔可能变长。没有业务流量时记录“角色验收完成，业务回报待验证”，在下一笔真实业务或获准的测试流量后补验。将操作编号、前后状态、操作结果和对账区间附入变更单。

## 4. 超时、中断或错误

| 现场情况 | 值班动作 |
|---|---|
| HTTP 断开、超时、409 或管理服务重启 | 先查 `GET /operations/<原编号>`。若已 done，做第 3 节验收。若仍在推进，等待；确认原执行已中断且原因已处理后，用原接口和保存的原请求完整重发。若查不到记录，核对主机、编号、控制目录、当前角色和 epoch，再决定是否原样重试。 |
| prepare、hold、drain 阶段决定放弃交接 | 旧主须仍健康且持原 epoch。hold/drain 可用下方 cancel 请求中止等待。prepare 仅在原执行已中断且仍停在该阶段时可取消；活动中的 prepare 持锁，取消请求可能一直等到交权完成后返回 409。遇到 409，立即用原编号查实际阶段。若已进入 cancelling，继续同一取消请求。确认 phase=cancelled，各品种入口仍指向旧主、epoch 未变、回报恢复。升级在 prepare 期间可能已替换目标备机；另查其版本与运行状态。 |
| demote、grant、promote、release、replace_old | 交权已开始，只能按原编号续办。replace_old 表示新主已接管，但原主升级尚未完成。此时新主继续服务，修复原主替换问题后再验收。 |
| stale expected epoch、resume pending、history/publication 不符、快照/WAL 异常，或旧主失联 | 核对实际角色及未完成操作；保存状态、操作记录和 worker 日志并升级处理。禁止用新编号绕过待办、强制升主、删除控制文件或用 bootstrap 重置权限。 |
| 已完成后需要切回 | 重新从第 1 节读取状态，用新编号、新 epoch 发起反向角色切换。升级完成后 a/b 都是新版，反向切换只改变主机，不会回退软件版本。 |

查询进度（另一终端请填实际端口与原编号）：

```bash
curl -fsS "$API/operations/$OP" | jq '{phase,old,target,cuts,workers}'
```

仅在上表允许取消时运行：

```bash
jq -n --arg id "$OP" '{id:$id}' |
  curl -sS -H 'Content-Type: application/json' --data-binary @- "$API/cancel" -w '\nHTTP %{http_code}\n'
```

升级时备机停进程的短时间内，聚合的 `GET /status` 可能返回 409；此时使用操作进度接口。替换进程的日志位于配置的 `control_dir/a.log` 和 `control_dir/b.log`。控制方只在确认旧主交权后授权新主，现场不要手动启动第二个发布者。配置示例见 [2026-12-09-matcher-ipc-handoff.md](../superpowers/specs/2026-12-09-matcher-ipc-handoff.md)，接口实现见 [matcher_admin.py](../../scripts/matcher_admin.py)。
