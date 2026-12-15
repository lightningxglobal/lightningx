# web-exchange 迁移评估

2026-12-15。Go 仓库 /Users/alphawu/work/go/src/matching 的 web/ 固定到 eefa97e3fac4fae5e28d06395070fa5dd6e113e5，最近的 web 提交 da7f53808。目标为 Rust matching 的 main 123fc96 上的 web-exchange/。旧 Vue 工程位于 /Users/alphawu/work/rs/exchange-frontend，保留用于对照。执行步骤见 [migration.md](migration.md)。

## 选择依据

旧 Vue 3 + Pinia + Element Plus 工程的客户端默认使用单个 /ws，按 JSON 读回报。当前两个网关都用 /ws，分别提供公私有数据，回报为二进制。即使沿用旧界面仍要改通信。Go 工程中的 React 19、TypeScript、Vite、Lightweight Charts 5、i18next、自有组件和订单交互可独立构建。已有 87 个单测文件及 Playwright 场景，覆盖定点数、行情断档、提交结果未知、平仓、反手和账户切换等行为。迁移全部产品模块，在浏览器适配 Rust，避免维护两个组件体系。

| 部分 | 预计复用 | 主要差异 |
|---|---:|---|
| UI、布局、主题、语言 | 95% | 品牌、帮助和合同下载 |
| 图表及技术指标 | 90% | 时间单位、周期、补历史 |
| 行情、深度、最近成交 | 80% | 全量快照与增量算法、字段精度 |
| 下单面板 | 75% | 合约规则、订单参数与拒绝原因 |
| 委托与成交 | 70% | 异步回报、关联键和恢复 |
| 账户、资产、认证 | 60% | 邮箱 JWT、资金与交易账户、权限 |
| REST / WS | 30% / 20% | 路由、错误、二进制、会话 |

首轮估算整体复用 65%～80%。工程与品牌 0.5～1 人日，行情 1～2，登录与私有连接 1～2，下撤单 2～3，资金仓位与历史 2～3，联合验收 1～2。合计约 8～13 人日，仅估算已有后端能力的首版，未计新服务能力。复用率与工期尚未实测。

## 迁移风险

- web/ 之外的 fixtures、错误码、开发者协议、Go 进程脚本有隐式依赖。迁移后需从干净 Rust checkout 独立构建，区分历史契约测试和真机结果。
- Go 的 POST 成功、错误码、refresh cookie、账户选择、盘口序号与 Rust 契约不同。只改 URL 会导致错误的登录或委托状态。
- lightning-data 当前 /api/symbols 提供名称，/api/instruments 提供 ID 对照。两者均不足以做下单校验。价格、数量和金额不能依赖界面缺省精度。
- PG 异步可见，查询落后时要保留更新的 WS 状态。不能把空列表解释成撤单成功。未验证用户隔离、断线恢复与精度前禁止实盘发布。
