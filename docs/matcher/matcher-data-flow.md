# 撮合主备的数据流与线程通信

本文对应 `alt/matcher-two-process` 分支的双进程实现，以一个合约、同机 A/B 两个槽位为例。A、B 是固定槽位，主备是可交换的角色。多个按用户分区的 OMS 都可以向同一个合约下单；每个 OMS 使用自己的发布会话，当前主槽的定序线程决定这些请求合并后的顺序。图中的 Aeron 数据通路使用 Media Driver，示例传输方式为 IPC。

## 1. 正常运行：A 主，B 备

```mermaid
flowchart TD
    OMS["多个 OMS：各自发布下单、撤单"] -->|"Aeron 合约委托流 / SBE，多发布会话"| S
    subgraph A["A 进程 · 主角色"]
        S["seq-合约：读 OMS，分配序号和业务时间"]
        M["match-合约：更新订单簿、生成回报"]
        W["matcher-wal：编码 WAL 记录、追加写"]
        F["matcher-wal-sync：批量同步"]
        S -->|"① rtrb 有界 SPSC 环：定序帧"| W
        S -->|"② 另一条 rtrb 有界 SPSC 环：同一定序帧"| M
        W -->|"std::sync::mpsc：已写批次"| F
        F -.->|"有界 sync_channel：归还批次缓冲"| W
    end
    subgraph B["B 进程 · 备角色"]
        BM["match-合约：按序执行，静默维护订单簿"]
        BS["seq-合约：稳态等待控制请求"]
    end
    S -->|"③ Aeron IPC：历史标识 + 定序帧，发往 B 的复制流"| BM
    W -->|"按偏移写 WAL 文件"| WAL[("同机共享的输入 WAL")]
    F -->|"同步 WAL 并发布连续耐久序号"| POS[("WAL 耐久位置")]
    WAL -.->|"缺帧或追赶时，由 B 的撮合线程顺序读取"| BM
    M -->|"Aeron：按目标 OMS 回报流发布 OrderUpdate"| OU["对应 OMS → 网关 → 客户"]
    M -->|"Aeron：发布成交数据"| T["成交流订阅方"]
    M -->|"Aeron：发布盘口深度快照"| MD["行情订阅方"]
```

- **同一笔请求怎样走。** A 的定序线程先确认 WAL 环和本地撮合环都有空间，再取请求、赋序。①②③是该线程的提交顺序。②入环后，撮合线程就可以消费并发送回报；它与 WAL 线程并行执行。Aeron 一次 poll 预读的帧先放在订阅端的小环里，由同一个定序线程取走；这与②的跨线程环是两处不同的缓冲。
- **背压在哪里起作用。** WAL 环或本地撮合环满，定序线程暂停取下一笔。向 B 的复制发布失败时，主槽记录失败，B 可从 WAL 补齐。普通回报不等待 B 确认，也不等待逐笔落盘。成交涉及两个 OMS 时，双方的订单更新分别送到各自的回报流。
- **核怎样分配。** 按示例部署，A 的定序、撮合各用一个专用核，WAL 追加和同步两个线程共用第三个核。B 的撮合线程用一个专用核；备用定序线程、各进程的主线程及管理线程使用共享管理核。交权后定序核和 WAL 核由新主使用。WAL 在正常接单期间就持续写入。

## 2. 计划热切换：A → B

**控制命令怎样到达业务线程。** 运维命令不混入 OMS 的下单流。下图对 A、B 均适用，每个槽位按合约提供 Unix socket。

```mermaid
flowchart LR
    CLI["matcher-ops"] -->|"本机 HTTP / JSON"| ADM["matcher_admin.py 管理服务"]
    ADM -->|"Unix domain socket / JSON"| E["槽内 matcher-admin 线程"]
    E -->|"mpsc::sync_channel 请求 + AtomicBool 提示"| M["match-合约"]
    M -->|"mpsc::channel 控制请求"| S["seq-合约"]
    S -.->|"每次请求的 sync_channel 应答"| M
    M -.->|"每次请求的 sync_channel 应答"| E
```

**H 是旧主最后分配的撮合输入序号。** 旧主另把带代号的 `Cut(H)` 放进给本机撮合线程的同一条 FIFO，排在 H 及此前所有委托后面。B 通过管理通道取得 H 和每个 OMS 的输入边界，用复制流或 WAL 追到 H。

```mermaid
sequenceDiagram
    participant O as 多个 OMS
    participant AS as A 定序线程
    participant AM as A 撮合线程
    participant C as 运维管理服务
    participant BS as B 定序线程
    participant BM as B 撮合线程
    C->>BS: prepare（经槽内控制链）
    O->>BS: 同一 Aeron 委托流，暂存原始请求
    Note over AS,BM: 准备期间 A 继续定序和发回报，B 撮合线程继续接收 A 的有序复制
    C->>AS: hold：停止接纳新请求，返回 H 和各 OMS 发布会话的边界
    AS->>AM: 本地 rtrb FIFO：此前的定序帧，然后是 Cut(H)
    AM-->>O: 排空截至 H 的必达回报（订单更新走各 OMS 的 Aeron 回报流）
    Note over AS,BM: A 已执行 H、消费本次 Cut、排空必达输出且 WAL 耐久到 H；B 已执行 H
    C->>BS: cover：核对输入覆盖；管理服务核对双方输出序号和发布身份
    C->>AS: demote：关闭旧 WAL 写者，记录交权回执，释放写权
    C->>C: 原子保存 authority.json：新 owner=B，epoch 加一
    C->>BS: promote：取得写锁，校验 WAL 末尾为 H，接续写入
    C->>BS: release：开放接单
    BS->>BM: 本地 rtrb FIFO：从 H+1 开始的定序帧
    BS-->>AM: Aeron IPC：反向复制给 A，A 从此静默执行
    BM-->>O: Aeron：B 接续原有回报序号发布
```

OMS 全程使用原来的下单和回报流。B 开放接单时按各 OMS 会话边界跳过 A 已接纳的输入，处理边界之后的暂存请求，再接续实时流。切换期间可能出现短暂的回报间隔。`drained` 表示旧主已排空本地必达发布，客户实际收到回报的时间还取决于下游消费。

**预读审计走旁路。** A 降主时把已预读、尚未定序的候选队列交给临时 `matcher-cut-audit` 线程。B 开放接单后，在相关会话的预读范围内，通过进程内 `mpsc` 把实际接纳位置交给自己的审计线程。两边分别写清单，管理服务的后台线程读取并核对，结果存入 SQLite。运维用 `matcher-ops report --id "$OP" --order-id "$ORDER_ID"` 查单；新主接单和客户回报不等待审计结果。

## 3. 滚动热升级：先换 B，再交权，最后换 A

```mermaid
sequenceDiagram
    participant C as 运维管理服务
    participant A as A 槽（起初为旧版主）
    participant D as 本地文件（每槽快照、共享 WAL）
    participant B as B 槽（起初为旧版备）
    C->>B: 控制链请求 snapshot
    B->>D: 撮合线程确认 WAL 耐久到当前执行位置并保存快照
    B-->>C: 快照完成应答
    C->>B: 对旧备进程发 SIGINT 并等待退出
    C->>B: 启动新版 B 可执行文件，角色为备
    D->>B: 新版 B 撮合线程恢复快照，重放其后 WAL
    A-->>B: Aeron IPC：继续追赶实时有序输入
    Note over A,B: B 替换和追赶期间，A 仍是唯一接单、发回报的一方
    C->>A: 按图 2 在 H 交权
    C->>B: 校验至 H 后 promote、release
    Note over A,B: B 新版主接单、写 WAL、发回报；A 旧版备静默跟随
    C->>A: 同样保存快照、停止旧版、启动新版 A
    D->>A: 新版 A 恢复本槽快照并重放 WAL
    B-->>A: Aeron IPC：反向实时复制
    C->>A: 核验版本、实际可执行文件及追赶位置
    Note over A,B: 结束时 B 是新版主，A 是新版备
```

两次进程替换都复用同一套恢复路径。运维验收还要检查实际 OMS 回报连续、成交双方数量一致，以及切换后线程的实际 CPU 掩码。操作步骤见 [matcher-hot-switch-upgrade.md](../ops/matcher-hot-switch-upgrade.md)。

实现入口：[pair_control.rs](../../services/matching-engine/src/matching/pair_control.rs)、[pair_thread.rs](../../services/matching-engine/src/matching/pair_thread.rs)、[local_feed.rs](../../services/matching-engine/src/matching/local_feed.rs)、[wal.rs](../../services/matching-engine/src/matching/wal.rs)、[replica.rs](../../services/matching-engine/src/matching/replica.rs)、[matcher_admin.py](../../scripts/matcher_admin.py)。
