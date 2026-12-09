# 主撮合定序与两进程交接实施计划

执行方式：在 matching-dual-ipc-send 工作树逐项实施，按阶段独立评审。设计依据：[2026-12-09-matcher-cold-recovery.md](../specs/2026-12-09-matcher-cold-recovery.md)。

## 目标与约束

每对撮合部署两个 exchange-engine。当前主进程订阅 OMS、逐品种定序、本地执行、向备机复制有序输入；WAL 文件写入和同步继续由后台线程处理。备机按主机给出的顺序静默执行。升主后接过输入、WAL 写权和业务输出权。整个过程沿用原 OMS 地址及流，支持多个 OMS 发布会话。单合约基准、即时发送双方回报和现有快照/WAL 可读性是验收条件。本次范围是同机主备；异机复制和断电后自动重建输入是独立交付。

## 1. 验证交接窗口的两路 OMS 输入

- [ ] 在 test-suite/matcher_upgrade.py 和 test-suite/examples/matcher_upgrade_probe.rs 增加只启动 a/b 的用例。两路独立 OMS 会话在切换前后持续发送可逐笔核对的下单和撤单。记录发单端成功发送的请求、两条回报流及成交，断言每个请求只执行一次。现有版本缺少 ingress 无法处理首笔请求，该用例应先失败。
- [ ] 在 libs/transport/src/aeron/aeron_transport/engine_side.rs 验证逐 image/session 获取命令末尾位置的能力。计划交接前让新主订阅相同 OMS 流，等待全部活跃 image 就绪，再由旧主停止定序。以旧主最后实际纳入定序的各会话位置为界，新主跳过重叠前缀并从各自下一笔接续；预读 ring 中尚未定序的请求必须纳入检查。先用 Linux 88 探针验证双发布者、会话更替和预读跨界。任何会话无法建立连续边界即取消交接、旧主继续服务；旧主已释放权限后保持停单。不得依据全局 H 推断各 OMS 的消费位置。若现有传输无法取得完整边界，先报告具体缺口再改协议。

## 2. 主撮合接单、复制和写 WAL

- [ ] 为 services/matching-engine/src/matching/wal.rs 增加在指定 H 续写的失败测试，覆盖末序号或历史不符、已有写者、旧快照和未持久尾部。完整既有历史只允许追加 H+1。新历史沿用独占创建。
- [ ] 修改 services/matching-engine/src/main.rs、matching/symbol_thread.rs 和 matching/replica.rs。复用已有主撮合本地执行路径以及 ingress 的原始帧定序路径，主进程一次赋予序号和时间，将同帧交给 WAL 和备机，本地执行并输出。保留解码一次的热路径。备机断连时允许主机继续，备机重连后按 WAL 补齐。旧主关闭写者前排空已接纳输入；新主核对 H、历史和写权再打开 WAL。验证旧主备角色互换后可反向复制、切回；去掉独立 ingress 角色和启动分支。

## 3. 管理、切换和滚动升级

- [ ] 在 scripts/test_matcher_admin.py、scripts/test_matcher_ops.py 先写双端点验收。修改 scripts/matcher_admin.py、scripts/matcher_ops.py 和 ops/matcher/pair.example.json，查询 a/b，向当前主发暂停，再验证双方到达 H、旧主回报已交接，移交唯一写权并由新主开放接单。覆盖重复请求、升级备机、取消切换、控制进程中途退出及旧主释放后接任失败。每次重试先读取两槽实际状态和持久操作记录。
- [ ] 核对所有生产启动示例、演练和性能脚本引用。目标拓扑只启动两个撮合；更新 docs/ops/matcher-hot-switch-upgrade.md 和 docs/ops/matcher-upgrade-test-agent.md 的启动、验证、恢复步骤；历史测量保留原拓扑标签。

## 4. Linux 88 验收

- [ ] 先跑受影响 Rust 和 Python 单测，再独立运行两进程 IPC 集成。演练双向切换、升级两槽、在旧主交权后立即终止旧主、新主独立接单，以及交权前强停主进程时安全停单或有依据地恢复。核对跨切换部分成交、余量撤单、双边回报、资金及 WAL 连续性。探针与真实双 OMS 证据分别报告。
- [ ] 相同构建、亲和性、负载和数据集下交替测试 main 与两进程分支，按 docs/perf/baseline.md 的单合约口径核对吞吐与尾延迟。记录进程/PID、核心、切换窗口、样本数和资源清理。逐阶段复核并提交，通过前不合入 main。
