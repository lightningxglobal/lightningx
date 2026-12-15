# 给功能包的说明（基座提供）

规划见 `docs/specs/web-exchange.md`。这份只写「基座已经做好、功能包照用」的约定；规划里写过的不重抄。
读者是做行情、交易、资产与记录、账户四个包的人。

## 1. 目录归属

```
web/src/
  app/        基座：路由表、外壳、登录守卫、会话、当前账户、两个数据流、交易页的格子、取数钩子
  shared/     基座：基础件、语义变量、多语言、偏好、格式化、错误文案与处置、能力判定
  api/        client.ts 是请求内核；每个领域一个文件
  features/<包>/   各包自己的：页面、组件、样式、语言包、夹具
  test/       全局测试准备与守卫的规格
```

| 包 | 只在这里写 | 页面入口（路由表从这里取，**不改路由表**） |
|---|---|---|
| 行情 | `features/market/`、`api/market.ts` | `features/market/pages.tsx`（`MarketsPage`）、`features/market/slots.tsx`（`TickerSlot`、`ChartSlot`、`BookSlot`） |
| 交易 | `features/trade/`、`api/trading.ts` | `features/trade/slots.tsx`（`OrderFormSlot`、`BottomSlot`、`RiskSlot`） |
| 资产与记录 | `features/assets/`、`api/history.ts`、`api/transfer.ts`（自己建） | `features/assets/pages.tsx` |
| 账户 | `features/account/`、`api/auth.ts`、`api/security.ts`、`api/apikeys.ts`（后两个自己建） | `features/account/pages.tsx` |

- 替换页面：改上表入口文件里**同名导出**的实现。名字与地址的对应在 `app/routes.tsx`。
- 要动 `app/`、`shared/`、别人的目录、`api/index.ts`、共用夹具 `testdata/fixtures`：告诉协调人。
- 基座已经提供、**只用不改**的读取：`api/instruments.ts`（合约表）、`api/orders.ts`（委托与成交）、
  `api/accountRead.ts`（余额、仓位，含 `account`／`positions` 频道帧的解码）、`api/riskParams.ts`、
  `api/platform.ts`、`api/depth.ts`。功能包新增的调用写进自己的领域文件，用 `api/client.ts` 的 `request()`。
- `api/index.ts` 是现有界面与测试用的汇总；新代码直接引用具体文件。
- `app/streams/useLive.ts` 与 `app/trade/LegacyLive.tsx` 现在只给行情包的盘口、最新价与行情条的最优买卖价供数（公共行情流上的盘口同步；最新价取最近一笔成交，没有成交时用最近一根 1 分钟 K 线的收盘价打底）；
  委托、成交、账户、仓位已归交易包（`features/trade/tradeData.tsx`），K 线与最近成交归行情包自己的取数。行情包把这三样改成自己取数之后，这两个文件与 `app/legacy.css` 可以删。新代码不要用。

## 2. 基础件（`shared/ui`，只从 `shared/ui` 引用）

开发环境打开 `/dev/components` 看每一个的各种状态与四个版式模板（顶上可切主题、涨跌配色、语言）。

| 基础件 | 用途 |
|---|---|
| `Button`、`IconButton` | `variant`：default／primary／buy／sell／danger／ghost；`loading` 是等待态 |
| `TextInput`、`NumberInput`、`Checkbox`、`Select` | 都带标签；`error` 显示在输入框旁并与它关联。`NumberInput` 的值是十进制字符串，按步长加减 |
| `Tabs` | `variant="underline"` 面板页签；`"segment"` 分段开关 |
| `Dialog`、`ConfirmDialog` | `ConfirmDialog danger` 用于不可逆操作：确认按钮不是默认焦点 |
| `Menu`、`Tooltip` | 下拉菜单；悬停说明（全值、UTC 时间） |
| `useToast()` | 轻提示：`kind` 为 info／success／error／fill／reject／cancel |
| `Notice`、`ErrorNotice`、`ErrorDetail` | 提示条；失败提示（本站文案＋详情＋按信封决定给不给重试） |
| `Panel` | 交易页面板外壳：标题栏、内部滚动、`state` 画五种状态 |
| `DataTable`、`Pagination` | 表格（数字列等宽右对齐）；上一页／下一页 |
| `StateView`、`Skeleton`、`EmptyState`、`ErrorState`、`StaleState`、`UnavailableState` | 数据区的五种状态 |
| `Num`、`Tag`、`LocalTime` | 数字（涨跌同时带正负号）；状态标签；本地时间（悬停给 UTC） |
| `PageLayout`、`DataTablePage`、`FormPage`、`FormSection` | 常规密度页的版式模板 |

四个版式模板：数据表格页（`DataTablePage`）、表单页（`FormPage`）、确认弹窗（`ConfirmDialog`）、
交易页面板外壳（`Panel`）。**照模板拼页面，不自己发明版式。**缺基础件或模板不够用：告诉协调人，由基座补。

通用钩子：

| 钩子 | 用途 |
|---|---|
| `shared/hooks/useAsyncAction` | 包一个异步动作：等待态同步置位、进行中再点不发第二次 |
| `shared/hooks/useForm` | 表单：校验不过不提交、不清空已填内容；同一份内容的重试复用幂等键 |
| `shared/hooks/useBreakpoint` | wide（≥1280）／medium／narrow（<768）。布局用 CSS 媒体查询，这个只管「某断点才渲染的元素」 |
| `shared/hooks/usePageTitle` | 浏览器标签标题 |
| `app/data/useRemote` | 一次 HTTP 读取 → `{ data, state, reload, setData }`，`state` 直接交给 `Panel`／`DataTable` |
| `app/data/useCursorPages` | 游标翻页，配 `DataTable` 与 `Pagination` |

## 3. 样式

- 颜色、字号、行高、字重、间距、圆角只用 `shared/styles/tokens.css` 的变量（`--up`、`--text-2`、`--fs-data`、`--sp-3`…）。
- 各包的样式写在自己目录的 `.css` 里，由用到它的组件 `import`。
- 涨跌用 `--up`／`--down`，买卖用 `--buy`／`--sell`，报错与不可逆操作用 `--danger`——三组互不借用。
- JS 里要色值（只有图表）：`shared/theme` 的 `cssVar('--up')`。
- 断点写法：`@media (max-width: 1279px)`、`@media (max-width: 767px)`。手机上可点击区域不小于 `var(--h-touch)`。

## 4. 文案与语言

- 界面语言：繁体中文（`zh-Hant`）与英文（`en`）。**组件里不出现写死的面向用户的文字。**
- 各包的文案在 `features/<包>/locales/zh-Hant.ts` 与 `en.ts`，命名空间就是包名：

  ```tsx
  const { t } = useTranslation('trade')      // 本包
  const { t: tc } = useTranslation()         // 全站共用（common）：重试、取消、状态、「—」
  t('form.submit', { side, base })
  ```

- 加一条文案：先加进 `zh-Hant.ts`（它是键的类型来源），再加进 `en.ts`（声明成 `typeof zhHant`，缺键、多键编译不过）。
  引用不存在的键编译不过；空串、两种语言的插值参数对不上由 `shared/i18n/i18n.test.ts` 报。
- 非组件代码（校验函数等）不返回文字，返回「文案键＋参数」，显示时再取词。先例：`features/trade/validate.ts`。
- 数字格式不随语言变；随语言变的只有文字、长日期写法、大数缩写（`shared/format/number.ts` 的 `formatCompact`）。
- 版面按较长的那种语言留量：两种语言都走查一遍。
- 加一种语言：`shared/prefs/prefs.ts` 的 `LANGUAGES` 加一项，补各处的语言包文件，不改组件。

**词表**（基座起草，待用户在设计确认点审；同一个概念全站一个词）：

| 概念 | 繁体中文 | English |
|---|---|---|
| 行情 / 交易 / 资产 / 记录 | 行情 / 交易 / 資產 / 紀錄 | Markets / Trade / Assets / History |
| 合约 | 合約 | contract |
| 盘口 / 最近成交 | 訂單簿 / 最新成交 | order book / recent trades |
| 委托 / 撤单 / 成交 | 委託 / 撤單 / 成交 | order / cancel / trade |
| 买入 / 卖出 | 買入 / 賣出 | buy / sell |
| 限价 / 有效方式 | 限價 / 有效方式 | limit / time in force |
| 只减仓 / 只挂单 | 只減倉 / 只掛單 | reduce-only / post-only |
| 仓位 / 杠杆 / 保证金 | 倉位 / 槓桿 / 保證金 | position / leverage / margin |
| 全仓 / 逐仓 | 全倉 / 逐倉 | cross / isolated |
| 标记价 / 指数价 / 最新价 | 標記價格 / 指數價格 / 最新價 | mark price / index price / last price |
| 强平 | 強制平倉 | liquidation |
| 资金账户 / 交易账户 / 划转 | 資金帳戶 / 交易帳戶 / 劃轉 | funding account / trading account / transfer |
| 账本流水 | 資金流水 | ledger |
| 余额 / 可用 | 餘額 / 可用 | balance / available |
| 登录 / 退出 / 注册 | 登入 / 登出 / 註冊 | log in / log out / sign up |
| 用户名 / 密码 / 邮箱 / 手机号 | 使用者名稱 / 密碼 / 電子郵件 / 手機號碼 | username / password / email / mobile number |
| 验证码 / 两步验证 / 恢复码 | 驗證碼 / 兩步驟驗證 / 復原碼 | verification code / two-step verification / recovery code |
| API Key | API 金鑰 | API key |
| 吃单方 / 挂单方 | 吃單 / 掛單 | taker / maker |

## 5. 错误

- 不直接显示服务端的 `err_msg`。`shared/errors/errors.ts`：
  - `describeError(e, scenario?)` → `{ message, code, requestId, serverMessage }`；`message` 是本站按错误码给的文案
    （`shared/i18n/locales/*/errors.ts`，全部错误码两种语言已写全）。特定场景要更具体的说法：在本包语言包里写，作为 `scenario` 传入。
  - 处置看信封的 `retry`：`dispositionOf(e)`、`canRetry(e)`、`retryAfterMs(e)`。写操作不自动重试。
  - `isScopeDenied`（2015，可能是邮箱未验证）、`isMfaRequired`（2016）、`isRateLimited`（3014）、
    `isTemporarilyUnavailable`（9001／9003）、`isAuthLost`（2009）。
  - `newIdempotencyKey()`：写操作一律带幂等键，同一次提交的重试用同一个键（`useForm` 已经这样做）。
- 界面上用 `<ErrorNotice error={e} onRetry={…} />`；数据区用 `useRemote` 返回的 `state`。
- 2009 不用自己处理跳转：请求层已刷新并重放一次；仍是 2009 时 `useRemote` 会交给会话。自己 `catch` 的地方调 `useSession().authLost()`。

## 6. 没开的能力（7.4）

判定方式：**不探测，看首次调用的应答**（`shared/errors/capability.ts`）。

- REST：路由不存在得 `404/1017` → `isNotEnabled(e)`。用 `useRemote(load, deps, { capability: 'ledger' })` 时自动变成
  `state.kind === 'unavailable'`，`Panel`／`DataTable` 画成「本环境未开启此功能」，不影响同页其他区块。
  **不传 `capability` 时 1017 照常是报错。**
- **1017 不只表示路由不存在**：按编号查不到委托、这个网关上没有该账户的账户数据，也是 `404/1017`。所以
  `capability`／`withCapability`／`isNotEnabled` 只用在**集合／路由级**的调用上（取余额、取账本列表、划转…），
  绝不用在「按编号查一个对象」的调用上。「账户数据缺失」与「能力没开」从应答上**分不开**，两种情况界面都显示
  「本环境未开启此功能」——这是已知的局限。
- 写操作：`withCapability('user-command', () => api.transfer(…))`，接住后用 `isNotEnabled(e)` 区分。
- 频道：订阅不存在的频道得错误帧 1004 → `isChannelNotEnabled(frame, 'account')`。
- K 线 4 小时、1 天周期得 `422/1001`：`isKlineIntervalUnavailable(e, interval)` 为真时只隐藏这两个周期；别的周期得 1001 是真的参数错误。
- `useCapability('api-keys')` 读已知结论（unknown／available／unavailable），入口可据此在「未开启」时隐藏。

## 7. 实时数据（如何订阅频道）

全站一条公共行情连接、一条私有连接，由 `app/streams/Streams.tsx` 持有；第一个订阅者出现才连，最后一个离开后留 3 秒再断。

```tsx
import { useChannels, usePublicStream, usePrivateStream } from '../../app/streams/Streams'

const stream = usePublicStream()
useChannels(stream, [`trades.${symbol}`, `ticker.${symbol}`], {
  onFrame: (f) => { if (f.kind === 'trade' && f.symbol === symbol) … },   // api/fromWire.ts 认识的帧
  onRaw: (v) => { … },            // 其余频道的原始 JSON：用自己领域文件里的解码器解
  onOpen: ({ reconnect }) => { … },                                      // 重连后要不要对账见规划 7.2
})
```

- 频道数组变了只发差量；组件卸载自动退订；传空数组 = 不订阅。每个订阅者会收到这条连接上的全部帧，自己按频道、合约挑。
- **首份数据在 `onOpen` 里用 HTTP 取，不要等首帧快照。** 订阅者接上一条已经连着的连接时会立刻收到一次
  `onOpen({ reconnect: false })`；但它要的频道如果已经被别的订阅者订着，服务端不会再推一次首帧快照。
- 带新令牌的 `session` 续期帧不会交给 `onRaw`。
- 私有流：`usePrivateStream()`，未登录时订阅不生效。`account`、`positions` 用
  `accountFrameFromWire(v)`／`positionsFrameFromWire(v)`（不是本频道的帧返回 `null`）；帧是完整视图，直接替换本地状态
  （`acctSeq` 更旧的丢掉，相等的保留）。
- 连接状态：`stream.status`；两条里较差的：`useConnectionStatus()`。断开时下单区要禁用并写明（6.7）。
- 平台状态：`usePlatformStatus()`（`RUNNING`／`PAUSED`／`UNKNOWN`；`UNKNOWN` 只提示、不禁用）。
- 身份：私有请求的令牌从 `useCurrentAccount()` 取（`account.token`），不要直接读会话（7.6）。
- HTTP 只取快照，有推送的数据不许定时轮询（7.2）。

## 8. 交易页

- 格子与断点在 `app/trade/TradeLayout.tsx`、`app/app.css`，功能包不改。手机上六个格子都保持挂载，只隐藏不在当前分区的。
- `useTradePage()`（`app/trade/TradePageContext.tsx`）：`sym`、`symbols`、`picked`（盘口点中的价格）、`pickPrice(price)`、
  `sideIntent`（手机底部买卖按钮按下的方向）。行情包与交易包只经它传递，互不引用。
- 盘口买卖各 10 档（`BOOK_LEVELS`）：1440×800 下整页不滚动，由 `e2e/smoke.spec.ts` 钉住。

## 9. 数字、时间、偏好

- 价格、数量、金额：线上十进制字符串 → `bigint`（`shared/format/fixed.ts`），显示用 `formatFixed`（定宽）、
  `formatAmount`（千分位）、`formatCompact`（缩写，悬停给全值）、`formatPercent`。**任何地方不经过 `number`**（eslint 拦）。
  豁免只有两处：`features/market/chartValue.ts`（图表）与 `shared/format/time.ts`（纪元毫秒）。
  K 线图的豁免范围（行情包第二轮登记）：lightweight-charts 只收 `number`，所以 `Chart.tsx` 喂数据时经 `toChartNumber`／`toChartTime` 把 bigint 转成 number，
  **只用于显示**；价格、时间的原始值始终留在 bigint 蜡烛里（`candles.ts` 的 `Candle`），十字光标的读数（开高低收、涨跌、量）按时间在 bigint 蜡烛里查、
  用 `formatFixed` 显示，不从图表库的 number 反读；图表库回调里的时间戳转本地时间标签也只在 `chartValue.ts` 里做（`chartTimeLabel`、`chartTickLabel`、`timeKey`）。
  这些 number 不进下单、校验或任何比较。
- 时间：`<LocalTime tsNs={…} />`；表头标时区：`` `${t('…')} (${zoneLabel()})` ``。
- 功能包之间不互相引用（eslint 拦）：两个包都要用的类型与函数放 `api/` 或 `shared/`，告诉协调人；盘口的数据结构在 `api/book.ts`。
- 偏好：只经 `shared/prefs/prefs.ts`（`getPref`／`setPref`／`usePref`），键是白名单：`language`、`theme`、`upDown`、
  `lastSymbol`、`klineInterval`、`confirmOrder`、`hideAmounts`、`hideSmallBalances`（后两个是资产页的开关）。**不许直接碰 `localStorage`，不许存任何凭据。**

## 10. 测试

- 命令：`cd web && npm run check`（tsc、eslint、stylelint、vitest）；真浏览器 `npm run e2e`。
- **测试固定在英文下跑**（`src/test/setup.ts`；Playwright 的 `locale: 'en-US'`），不依赖机器的语言设置。
  按角色、标签、测试标识查找，或按英文文案断言。要测另一种语言：`await i18n.changeLanguage('zh-Hant')`，用例结束会自动切回。
- 组件规格文件首行写 `// @vitest-environment jsdom`。需要外壳与路由的，照 `app/routing.test.tsx` 的 `start(path)`。
- 打开的 `Menu`／`Dialog` 会把页面其余部分对读屏隐藏：这时按角色查页面上的元素要加 `{ hidden: true }`。
- 在 jsdom 里打开 `Menu`／`Select`：`fireEvent.keyDown(trigger, { key: 'Enter' })`；切 `Tabs`：`fireEvent.mouseDown(tab, { button: 0 })`。
- 测试里也不许用 `Number()`／`parseInt`（守卫对测试文件同样生效）。
- 新夹具放 `features/<包>/fixtures/`。
- 机器守卫（`src/test/featureGuards.test.ts` 证明它们会拦）：`features/` 下禁止色值字面量、写死的字号与间距、
  内联样式字面量、直接引用 `radix-ui`、引用别的功能包、直接用 `localStorage`／`sessionStorage`、写死的界面文字（含任何中日韩文字的字面量）。
- 视觉回归只比 `/dev/components`（`e2e/visual.spec.ts`，两套主题）。基准图在用户确认外观后用 `npm run e2e:baseline` 生成；
  之前这一步是跳过的。

## 11. 两套测试拓扑各能提供什么（基座查明，2026-11-14）

`make e2e` 起单进程 `matchd`；`make e2e-split` 起 `test/splitdev`（要 Java、`deploy/aeron/.build` 的 jar、
compose 的 `redis`、`redis-replica`、`timescaledb-test`）。

| 能力（`x-requires`） | `matchd` | `splitdev` | 依据 |
|---|---|---|---|
| accounts（余额、仓位、`account`／`positions` 频道） | 无 | 无 | 网关要 `-account-stream`，两边都没给 |
| risk-params | 无 | 无 | 依赖 accounts |
| user-command（划转、杠杆、模式、逐仓保证金） | 无 | **有** | gatewayd 总是注册 |
| test-coins | 无 | 路由在，**恒得 `422/1001`** | 身份夹具对它一律 403 |
| ledger | 无 | 无 | 没有 ledgerproj |
| email-verification、email-change、account-security、api-keys | 无 | 无 | 要 `-api-key-auth` 与真 accountd |
| `platform-status`、`platform` 频道 | 有，恒为 `UNKNOWN` | 有，恒为 `UNKNOWN` | 没有暂停状态的来源 |
| `market/ticker`、`trades`、`funding/history`、`currency`，`ticker.{symbol}` 频道 | 无（`404/1017`；频道 1004） | **有** | 只有公共行情网关提供 |
| K 线 4 小时、1 天 | 无（`422/1001`） | **有** | 要行情历史库 |
| `market/index`、`market/funding`，`mark`／`index`／`funding` 频道 | 路由在，`available: false`、不推送 | **有** | matchd 没有标记价来源 |
| 盘口、成交、最优档、1 分钟 K 线、委托、成交回报 | 有 | 有 | |
| 两步登录（`auth/login/mfa`） | 不支持 | 不支持 | |

- **邮箱验证码、改邮箱验证码、绑定验证器要的邮箱验证码、重置密码的码：两套拓扑都取不到。**
  这些路由本身就没注册；重置密码的申请在两边都只回 `200 {}`，不发任何东西。
  机制是有的——accountd 的 `-insecure-mail-capture-dir DIR` 会把每封邮件写成一个文件（`to:`／`code:`），
  同机的 Playwright 用例可以读——但两套拓扑都不起 accountd。
- splitdev 的余额来自开发入金接口：`POST <faucet>/fund {"account_id":"N"}` → 100 万 USDT 进交易账户
  （`e2e/helpers.ts` 的 `newAccount` 已经在调）。
- 结论：5.2 里依赖 accounts／risk-params 的行、5.3 的账本与测试币、5.4 除登录注册外的全部，
  **功能包用 vitest 加夹具覆盖，并在收尾包登记为「未经真浏览器验证」**；除非协调人另外安排一套带 accountd 的拓扑。

## 12. 本地看真实数据

日常：`npm run dev`（5174）连长期的 `matchd`（8091）——只有上表 `matchd` 那一列。

要公共行情网关的数据与 user-command，起 splitdev（就是 `playwright.split.config.ts` 做的事，换一组不冲突的端口）：

```sh
# 前置：Java 17+；make aeron-deps（取 jar）；docker compose up -d redis redis-replica timescaledb-test
cd <仓库根>
go build -tags riskdtestopen -o /tmp/splitdev-bin/ ./cmd/matcherd ./cmd/gatewayd ./cmd/redisrelayd ./cmd/riskd \
  ./cmd/mdsd ./cmd/pubgatewayd ./cmd/riskfeedd ./cmd/riskctl ./test/splitdev
/tmp/splitdev-bin/splitdev -bin /tmp/splitdev-bin \
  -gateway-listen 127.0.0.1:28091 -public-listen 127.0.0.1:28092 \
  -public-internal 127.0.0.1:28093 -faucet-listen 127.0.0.1:28094
# 等它打印 splitdev.ready …；另开一个终端：
cd web && MATCHING_API=http://127.0.0.1:28091 MATCHING_PUBLIC_API=http://127.0.0.1:28092 \
  npx vite --port 25174 --strictPort --host 127.0.0.1
# 入金：curl -XPOST 127.0.0.1:28094/fund -d '{"account_id":"N"}'
```

（以上命令行是读代码整理的，基座没有实跑：本工作树没有 jar，本机也没起那三个容器。）

**全部能力**（余额、仓位、账本、安全、API Key、邮箱验证）今天只有带真 accountd 的部署才有：
仓库里现成的是 `docker-compose.yml` 的 `system` 分组（用法见 `deploy/compose/README.md`，网关 18090、公共行情网关 18091，
要另起 PG 高可用栈；文件头自述「整套从未被真正启动过」），以及 `make itest-acc0` 的测试台（是一次性的 Go 测试，不是常驻环境）。
把其中一套跑成可供前端开发用的常驻环境不是基座的事，需要协调人决定由谁做。

## 13. 开发用的模拟数据层

后端没有某项能力（比如没起 accountd）时，开发者要能在 dev 服务器上看到界面。通用做法（账户包先落地）：

- **fetch 外壳**：`api/mockFetch.ts`。`registerMockRoute({ name, match, handle, delayMs })` 登记一组路由；匹配的请求由 `handle` 应答
  （返回 `null` = 这组里没有这条，外壳回 `404/1017`，与真后端没开这项能力时一致），其余请求原样放行。真实的接口封装不知道模拟层在不在，
  关掉开关就是真后端。状态由处理器放在内存里，**不写任何浏览器存储**，整页刷新即重置。
- **「模拟数据」标记**：应用外壳（`app/shell/MockBar.tsx`，挂在顶栏下面）只有一条常驻细窄条；各包用 `registerMockBadge({ id, title, info, Extra })`
  （`app/shell/mockRegistry.ts`）登记自己的一项，`Extra` 放这个包要的附加按钮（账户包放「模拟信箱」）。没有登记就不占位置。
- **开关**：只在开发服务器里有效，生产构建里整块被摇掉（登记方自己守住 `import.meta.env.DEV`）。
  环境变量 `VITE_MOCK_<名字>=1`，或打开任一地址时带 `?mock-<名字>=1`（站内跳转保持，整页刷新要再带）。账户包：`?mock-account=1`。
- **账户包的模拟层**（`api/accountMock.ts`）：示范账户 `demo`、`demo2fa`（密码 `password1`，后者开了验证器），所有验证码一律 `123456`，
  重置码在「模拟信箱」里取；每条写路由只接受合同里的字段（多一个未知字段就是 `422/1001`），API Key 创建按 `Idempotency-Key` 重放。
  模拟令牌真后端不认：只用来看账户页，去交易页会因私有连接 `2009` 被踢回登录页。
- **资产与记录包的模拟层**（`api/assetsMock.ts`，开关在 `features/assets/mock.tsx`）：`?mock-assets=1`（或环境变量 `VITE_MOCK_ASSETS=1`），不带参数的整页刷新会关掉。
  模拟 GET `balance`／`orders`／`fills`／`ledger` 与 POST `transfer`／`transfer-out`，别的请求放行；用真后端的登录账户（如 demo_57755）即可，令牌模拟层不检查。
  数据：USDT、BTC（有持仓但缺标记价，演示合同里「缺的值不出现」）、ETH、USDC、DOGE；180 张委托（含 5 张没有编号的被拒单）与对应成交、220 行账本（含余额未知、`complete: false` 的一段）；
  划转会改余额并往账本加两条流水，同幂等键重放得 `duplicate: true`；划入超单笔上限得 1001、超当日累计得 3002，划出第 6 次起得 3002。
  测试币：POST／GET `test-coins` 也在模拟里（每次发放 20000 USDT，两次申请至少隔 20 秒，间隔内得 429／3014 带 `retry_after_ms`；每第 3 次申请先回 `pending`、5 秒后读记录时才入账；同幂等键重发返回已有那条）。
  **开着它时交易页的「当前委托」读到的也是模拟委托**（同一个 `GET orders`）；POST 一律放行到真后端。
- **偏好键**：资产与记录包往偏好白名单加了 `hideAmounts`、`hideSmallBalances`（布尔，`shared/prefs/prefs.ts`）。
- **交易包的模拟层**（`api/tradeMock.ts`，开关 `features/trade/mock.tsx`）：`?mock-trade=1`（或 `VITE_MOCK_TRADE=1`），与 `?mock-account=1`（登录用示范账号 `demo`／`password1`）、`?mock-market=1` 可同时开。
  模拟 `balance`／`positions`／`risk-params`／`platform-status`／`leverage`／`margin-mode`／`orders`（下单、撤单、全撤、列表）／`fills`，并替身私有连接（模拟令牌真后端不认，不替身会被踢回登录页）。
  状态在内存里，价量金额全是 bigint：改杠杆会真的改初始保证金、可用、保证金率、强平价；挂单占预留保证金；买价不低于标记价（卖价不高于）的限价单按标记价立即成交并改仓位；
  改杠杆在有挂单时得 `409/6004`、现有名义额超过所选杠杆档位上限得 `3008`；切模式有持仓或挂单得 `6004`；`Idempotency-Key` 重放得 `duplicate: true`。BTC_USDT 初始有 0.5 的多仓，ETH_USDT 没有（设过杠杆后才有仓位行）。
  与别的模拟层同路径冲突时（如同时开 `mock-assets` 也应答 `balance`），外壳取先注册的那一组。生产构建里处理器代码整段被摇掉（`vite build` 后 grep 过）；只有词表里的两句说明文字会留在语言包里。
- **待收敛**：行情包（web-market）用 `?mock-market=1` 做了它自己在 api 层的行情模拟，没有走这个外壳与标记。两边稳定后要合并成同一套
  （同一个 `registerMockRoute` 与同一条标记），现在互不触碰。

## 13a. 首页（`/`）

- 路由：`/` 渲染 `features/home/pages.tsx` 的 `HomePage`，不再跳 `/markets`；`app/paths.ts` 的 `HOME` 是 `'/'`（登录后默认回跳、「页面不存在」页的链接、顶栏品牌链接都指向它）。`/markets` 仍是行情列表。
- 站名与标志只在 `shared/brand.ts` 一处配置，首页取 `BRAND.name`。
- 行情数据经 `app/data/useTickerTable.ts`：它是行情包钩子（真数据 `useRealMarketTable`、模拟 `useMockTickers`）的只读转发，因为功能包之间不许互相引用；选择规则与 `features/market/pages.tsx` 一致（`?mock-market=1` 用模拟行情）。行情包改了那两个钩子的签名要同步这个文件。
- 首页取合约表前 8 个：主视觉小卡显示前 4 个，下面列表 8 个；24 小时行情首屏 REST 一次、之后听 `ticker.{symbol}` 推送，不轮询。「立即交易」直接去 `/trade`（交易页自己处理上次看的合约）。
- 已登录多一行账户概况（有 USDT 用 USDT，否则第一个合计不为 0 的币种；读口没开则整行不显示），位置在合约列表之后，晚到的数据不推动上面的版面。
- **首页不含**：任何统计数字（用户数、成交额、排名）、充值提现、KYC、赚币、对外文档链接（今天没有）、公司信息（版权只有站名占位）。
- 新增的字号 token：`--fs-display`、`--lh-display`（主视觉标题用）。样式不用渐变（6.4）。

## 14. 已知缺口（功能包登记）

- **账户包：状态读口缺失**。「邮箱是否已验证」「验证器是否启用」今天没有读口，安全中心对这两项显示「未知」，只记本次页面里亲眼见到的结果。
- **账户包：认证页的回跳**。`app/paths.ts` 的 `safeNext` 把 `/verify-email`、`/reset-password` 当认证页，登录后不会回跳到它们；
  注册后去验证页走的是账户包自己的交接（`features/account/common.tsx` 的 `deferEnter`），不是 `next`。

- **行情包：微小跌幅显示为红色 0.00%**。行情条的涨跌幅按两位小数向零截断，跌幅小于 0.005% 时显示「-0.00%」且按方向着红色（方向取自未截断的值）。

- **资产与记录包：与规划 5.3 的已知差异**。①「资金费记录」「划转记录」没有独立路由（路由表只有 orders、fills、ledger）：它们就是账本页「类型」下拉里的资金费、划转两项，类型筛选接口没有、只作用于已载入的一页，页面已写明。
  ②资产总览按币种分别算，不跨币种求和（没有把各币种折成同一计价币的价格读口）。③划转的单笔与每日累计上限今天没有读口，页面只写总说明。错误码按方向给文案：划入超单笔上限与位数超精度都是 `1001`（文案写「可能超过单笔上限或位数超过精度」），划入超当日累计是 `3002`；划出没有单笔与日累计上限，`3002` 是「未过期的划出记录数达系统上限」（用户无法马上解决，文案不同），`3001` 是可划额度不足。
  ④权益口径按合同：`total` 是现金合计（资金账户合计 + 交易账户现金，不含未实现盈亏），`equity` 才是权益（缺标记价时不出现，页面显示「—」并提示）；总览的「总权益」用 `equity`，「现金合计」另列。⑤成交页的方向筛选只作用于当前页（接口没有该参数）。⑥委托翻页只用 `before_id`（`request` 取不到 `X-Next-Cursor`）：页尾连续的 0 号行（风控直接拒绝、没有编号）顺延到下一页，整页都是 0 号行时续翻不了，页面提示。游标失效（6010）回到第一页。
  ⑦5.3 各行目前都只对模拟数据验证过（`?mock-assets=1`），是欠账；测试币申请本轮未做。

- **交易包：已知取值与没做到的**。①风险条保证金率（维持保证金 ÷ 权益）≥50% 变黄、≥80% 变红：这是界面分级线（`features/trade/RiskBar.tsx` 的 `WARN_AT`／`DANGER_AT`），不是风控口径，强平与否以服务端 `risk_state`（`liquidate`）与 `liquidating` 为准。
  ②手机下单区用基座的「下单」分区，本轮没做底部抽屉。③没做逐仓保证金调整（`POST isolated-margin`）；下单区没有限价带警告（交易包取不到标记价）、没有手续费估算（没有费率读口）。
  ④余额、仓位、风险参数、杠杆与模式、全撤、平仓目前只对夹具与拦截的应答验证过（单进程后端没有这些读口），是欠账；对真后端验证过的是限价下单、撤单、委托列表与 `platform` 频道。
  ⑤私有流（orders、fills、account、positions）的订阅、重拉与错误提示归交易包（`tradeData.tsx`）；`useLive` 只管公共行情，不再订私有频道、不再拉委托成交。私有流上错误是轻提示（本站文案加错误码与频道，服务端原文不显示），`account`／`positions`／`platform` 得 1004 视为「能力不在」静默；交易包只在余额读取成功之后才订 `account`／`positions`。交易数据层（`TradeBoundary`）放在交易页按合约重建的那一层外面，换合约时订阅不重建。
  ⑥快捷档同时受合约的 `max_qty_limit`（instruments 的可选字段，目录扩展可用时才有）、单笔名义额上限与杠杆档位上限约束；没有该字段就没有这一项上限。

- **行情包：`?mock-market=1` 模拟行情**（只开发服务器；生产包摇掉，`vite build` 后 grep 过）。打开后交易页的行情条、K 线（两天 1 分钟历史，随时间滚动）、
  盘口（带深度、每秒重排）、最近成交，和 `/markets` 的全部合约都读同一个引擎（`features/market/marketMock.ts`），彼此一致；顶栏下面的「模拟数据」条经 `registerMockBadge` 登记。
  不依赖登录，不写任何存储，整页刷新要重新带参数。
- **行情包：订阅的上限（公共行情网关）**：一条订阅消息最多 14 个频道、每连接最多 64 个订阅。`api/ws.ts` 的 `WsClient` 已经按 14 个一条分批发送（订阅、退订、重连重发都一样），
  并且已订的总数不超过 64；放不下的留在队列里，等别的频道退订腾出名额再发。`/markets`：每个合约 3 个频道（ticker、mark、funding），合约不多（合计不超过 48 个频道）时全订，
  标记价、资金费率两列才有数据；合约多时只订前 48 个合约的 ticker，其余合约只有首屏 REST 快照、不随推送更新，标记价与资金费率列不出现（列「有数据才显示」）。
- **行情包：K 线向左翻历史**：图表的可见范围走到已载入蜡烛的左缘附近（逻辑范围左侧不足 30 根，且用户拖／缩／滚过图——刚适配完视野那一次不算）时，
  按 `end_time` = 已载入最早一根的开盘时间向前取一页（500 根），不依赖 `X-Next-End-Time` 头（等价，所以没改 `client.ts`）。窗口可能少于 500 根甚至为空，
  所以空页不判到头：把终点移到窗口下沿再试，连续 3 页都空才算到头；终点小于一个周期（向下取整为 0）也算到头。到头后不再请求，换周期／合约才重置。
  向左翻遇到 `422/1001`（没有时间范围支持，如单进程 matchd）就判到头并记下，之后任何周期都不再请求；遇 `9001` 按 `retry_after_ms` 退避，别的失败至少隔 1 秒才许再试，用户贴着左缘拖也不会连续重发。
  同时只有一个在飞；换周期／合约时在飞的那页作废、晚到的丢掉（防串合约）；失败不判到头，下次走到左缘再试。合并按开盘时间去重、升序，
  并把视口按新增的根数平移回去，用户看到的位置不跳（不重新适配视野）；左缘有「载入更早的 K 线…」的轻量指示。
  **内存上限**：已载入到 5000 根（`klinePaging.ts` 的 `MAX_LOADED`）就不再向左翻（不丢弃最新的一端，那里有实时更新）；实时更新可再多留，总数不超过 6000 根（`MAX_CANDLES`）。
  模拟层按同一套 `end_time` 语义应答：1 分钟往回约 5 万根，更大周期往回三年，过了之后给空页。
- **行情包：1 天周期进行中的那一根可能不全**：该周期的开盘价、最高、最低靠 1 分钟蜡烛合成。有 K 线历史存储的部署按时间范围分页取（最多 3 页）；没有时间范围支持的部署（单进程 matchd，对时间参数回 `422/1001`）只能取最新 500 根 1 分钟，超过 500 分钟的周期合成不全。
- **行情包：`useLive`（基座）仍在取 1 分钟 K 线**：交易页的 K 线现在由 `useKlines` 自己取与订阅，`useLive` 的 `candles` 已没有读者，却还在每次成交后防抖重取 `market/klines`，收尾包删 `useLive`／`LegacyLive` 时一并去掉。
- **行情包：实时更新的兜底与恢复**：后端不推 `kline.{symbol}.1m`（单进程 matchd）时，用 `trades` 帧触发 1 分钟快照重取——节流（约每秒最多一次）、同时只有一个在飞，本次订阅一旦收到过非快照的 kline 更新帧就永久关闭；
  兜底取失败时图上提示「行情暂停」。`kline` 的快照帧：订阅后的第一帧照常处理，之后每一帧（网关内部队列溢出时不发 stale、直接重订阅重发快照）都重取已收盘的蜡烛补缺口。
  首屏载入与最近成交历史遇 `9001` 按 `retry_after_ms` 退避自己重试（最多 5 次），不停在错误上。进行中周期的起点优先取手上最近一根蜡烛的时间，浏览器时钟只在什么都没有时兜底。
- **行情包：4 小时、1 天周期的「不支持」只在第一次选到时才知道**（7.4：不探测，看首次调用的应答）；选到之后这两个页签禁用并给提示，当前周期回退到 1 小时。

## 15. 运行时依赖（功能包新增的登记在这里）

| 依赖 | 版本 | 用在哪 | 为什么选它 |
|---|---|---|---|
| `qrcode-generator` | 2.0.4（精确版本） | 账户包：绑定验证器时把 `otpauth://` 地址画成二维码（`features/account/QrCode.tsx`） | MIT、零依赖、纯本地生成，自带类型；只被动态 `import()`，打开绑定对话框才加载，不进主包。选项里别的（`qrcode` 带 node 端代码与依赖，体积更大；自己写编码器代价高、易错）不如它。二维码画成内联 SVG，底色与码点用固定的白与近黑，四周留 4 格静区，深色主题下也能扫；不经外部服务、不写存储、不打印，只存在于绑定对话框的状态里。 |

## 16. 规划第 5 节逐行验证登记（收尾包）

两栏二选一：**真浏览器**＝`make e2e`（单进程 `matchd`）里有用例走过；**只由 vitest**＝夹具、拦截或模拟应答验证，原因写在后面。
`make e2e-split` 本机缺 Aeron 的 jar 与 compose 容器，**未跑**；所以依赖 `user-command`（划转、杠杆、模式）的真后端验证目前没有。

| 行 | 验证 | 说明（只由 vitest 的原因） |
|---|---|---|
| 5.1 合约列表、点行进交易页 | 真浏览器（合约表、行情页点合约行进交易页：`journey`；换合约：`trading`）；24 小时统计只由 vitest | `matchd` 没有公共行情网关：`market/ticker`、`ticker.{symbol}` 得 404／1004，页面降级显示「—」 |
| 5.1 行情条（最新价、标记价、指数价、资金费率、倒计时） | 最新价真浏览器（`trading`）；其余只由 vitest | `matchd` 没有标记价来源，`market/index`、`market/funding` 得 `available: false` |
| 5.1 K 线与周期 | 1 分钟真浏览器（`trading` 看到蜡烛提示不再出现）；4 小时、1 天只由 vitest | 单进程没有行情历史库，4 小时、1 天得 `422/1001`（页面隐藏这两档） |
| 5.1 盘口、点价带入 | 真浏览器（`trading` 看盘口随成交翻面；`journey` 先挂一张不会成交的单再点盘口价格，价格框带入） | — |
| 5.1 最近成交 | 只由 vitest | `matchd` 没有 `market/trades`、`trades` 的公共网关版本 |
| 5.1 资金费率历史 | 只由 vitest | 同上，公共行情网关才有 |
| 5.1 合约规格（限价带、杠杆档位） | 只由 vitest | `risk-params` 单进程没有 |
| 5.2 限价下单、有效方式、只减仓 | 限价与有效方式真浏览器（`trading`、`journey`）；只减仓只由 vitest | 单进程没有前置风控判断权，`reduce_only` 得 `422/1001` |
| 5.2 下单前本地校验与警告 | 步长、最小量真浏览器（`trading`）；限价带、名义额、挂单数、可用余额警告只由 vitest | 依赖 `risk-params`／`balance`，单进程没有 |
| 5.2 杠杆调整、全仓与逐仓切换 | 只由 vitest | `user-command` 单进程没有；`e2e-split` 有但本机没跑 |
| 5.2 当前委托、撤单、全撤 | 撤单真浏览器（`trading`、`journey`）；全撤只由 vitest | 全撤的确认与结果没有用例走真后端（后续补：不依赖账户能力，可补） |
| 5.2 仓位、平仓 | 只由 vitest | `positions` 需要 `accounts`，单进程没有 |
| 5.2 调整逐仓保证金 | 未做（交易包第一轮没做） | — |
| 5.2 账户风险条 | 「本环境未开启」降级真浏览器；数值与分级只由 vitest | `balance`／`account` 单进程没有 |
| 5.2 平台暂停、只许平仓、停牌提示 | 只由 vitest | 单进程的平台状态恒为 `UNKNOWN`（只提示不禁用），没有暂停来源 |
| 5.2 写操作被拒 2015 的提示 | 只由 vitest | 没有权限不足的测试账户可造 |
| 5.3 资产总览 | 「未开启」降级真浏览器；数值只由 vitest | `balance` 单进程没有 |
| 5.3 划转 | 只由 vitest | `user-command` 单进程没有 |
| 5.3 测试币 | 只由 vitest | `test-coins` 两种拓扑都不可用（`splitdev` 恒得 `422/1001`） |
| 5.3 账本流水、资金费记录 | 「未开启」降级真浏览器；数据只由 vitest | `ledger` 两种拓扑都没有 |
| 5.3 历史委托、历史成交 | 真浏览器（`smoke` 打开页面、`trading` 的历史委托页签）；筛选与翻页只由 vitest | 单进程里数据太少，翻页要几十条才有第二页 |
| 5.4 注册 | 真浏览器（`auth`；邮箱必填由 vitest） | — |
| 5.4 邮箱验证 | 只由 vitest | 两种拓扑都不起 accountd，取不到邮箱验证码（见第 11 节） |
| 5.4 登录、两步验证第二步 | 登录与失败真浏览器（`auth`）；第二步只由 vitest | 单进程不支持 `auth/login/mfa` |
| 5.4 忘记密码 | 只由 vitest | 重置码取不到（申请在两边都只回 `200 {}`） |
| 5.4 退出、令牌续期、会话在别处被注销 | 真浏览器（`auth`、`trading`） | — |
| 5.4 改密、退出所有设备、自助冻结 | 只由 vitest | `account-security` 需要真 accountd |
| 5.4 验证器、恢复码 | 只由 vitest | 同上，并且绑定要邮箱验证码 |
| 5.4 更换邮箱 | 只由 vitest | `email-change` 需要真 accountd |
| 5.4 API Key | 「未开启」降级真浏览器（`smoke` 断言 `state-unavailable` 且没有 alert）；创建、撤销只由 vitest | `api-keys` 需要 `-api-key-auth` 与真 accountd |
| 第 3 条主流程：未登录看行情→点下单被引导登录→登录后回原合约 | 真浏览器（`journey`） | — |
| 键盘走完下单主流程 | 单进程拓扑里能做的那一段真浏览器（`journey`：价格框与数量框落脚后，全靠 Tab 走到提交、确认弹窗、撤单按钮，无鼠标）；规划的「主流程 1」（含划转、仓位、杠杆）只由 vitest | 单进程拓扑没有这些能力 |

## 17. 设计走查（收尾包）

**做法**：`/private/tmp/…/scratchpad/walk.mjs`（Playwright，对 5174 连真后端）逐页 × 深浅两套主题 × 1440／768／375 三个宽度 × 繁体中文／英文，共 156 张整页截图
（落地页、行情、交易、资产、三个记录页、账户概况／安全／交易账户／API Key、登录、注册），每张同时跑自动检查：横向溢出、文字对比度（按元素的实际前景色与叠加后的背景色算 WCAG 比值）、省略号截断、手机宽度下可点击区域尺寸、控制台报错。
自动检查覆盖全部 156 张；**人工逐张看过的只有约 15 张**：深色英文的交易页（1440、768、375）、资产、首页、行情（375）、账户安全（375）；深色繁体中文的交易页（1440）、记录（768）、首页（375）；红涨绿跌下的下单区。浅色主题与其余组合只有自动检查（交易页浅色另在交易包第一轮截图看过），没有逐张看。资产包、行情包在各自修完问题后另重拍并看过相关页的截图（由他们看，不在这 156 张里）。
对比度是自己写的算法，不是 axe-core（没有新增依赖）。

**6.4–6.8 逐条**

| 条 | 结果 |
|---|---|
| 6.4 两套主题、语义变量 | 通过：156 张里只有交易页之外的几处占位符「—」在浅色下比值 4.30（次要说明，规划要求 ≥3.0）；数据与正文文字都 ≥4.5；`.ui-state-hint`、输入框后缀恰好 4.50 |
| 6.4 涨跌配色切换后三组颜色独立 | **发现并修了一处**：「已连接」圆点、成功提示条、成交轻提示、「当前」「已启用」标签借用了涨色，红涨绿跌时会变红，读起来像出错。新增语义变量 `--ok`（固定绿色，不跟涨跌配色走）与标签色调 `ok`；买卖、涨跌、危险色不动 |
| 6.5 数字等宽右对齐、不跳 | 通过（表格数字列右对齐；刷新时行高固定） |
| 6.5 1440×800 交易页整页不滚动 | 通过：`smoke` 用例钉住；走查里 1440×900 四种主题×语言下 `scrollHeight` 都等于 `innerHeight` |
| 6.6 三个断点 | **修了两处**：768 宽英文顶栏放不下（导航＋连接状态文字＋账户＋用户名）横向溢出，768–899 也把连接状态收成圆点；768 宽交易页底部页签条里「全部撤单」盖住「成交」页签，改成窄于 1280 时附加内容另起一行 |
| 6.6 手机可点击区域 ≥44 像素 | **修了**站名链接、行情条的合约切换按钮与说明图标；**没修**：句子里的行内链接（忘记密码、去注册）、行情页表格行里合约名链接（整行可点）；K 线周期按钮宽度后来由行情包修了 |
| 6.7 只用键盘走完下单主流程 | 通过：`journey` 用例从价格框到确认弹窗到撤单全程没有鼠标点击；上下键按最小变动价位加减；被禁用的快捷档不在 Tab 顺序里；确认弹窗打开时焦点在确认按钮上；焦点环清晰可见 |
| 6.7 减少动态效果 | 通过：`base.css` 有全局的 `prefers-reduced-motion` 规则 |
| 6.7 时间标时区 | 通过：表头写 `(UTC+11)` 这类本地时区，悬停给 UTC |
| 6.8 两种语言版面 | 通过：英文与繁体中文下自动检查没有省略号截断；人工看过的页没有按钮或页签被截断 |

**走查中发现、后来已修的**（资产包、行情包、我；资产包与行情包据他们的报告重拍并看过，我没有重看那几张）：记录页 768 宽委托表被卡片裁掉右几列（资产包改成按容器宽度藏次要列、再窄改卡片，并给宽度切换加了 16 像素滞后，防止滚动条出现／消失造成来回跳）；行情条 768 宽说明图标盖住「指数价格」（行情包）；交易页 768 宽盘口列下方空白（行情包）；K 线周期按钮宽度不足 44 像素（行情包）；`.ok` 这类借用涨色的状态标签（我，见上表 6.4 一行，另补了 `Security`、`Overview` 恢复码、资产页风险状态三处，并加了 `statusTone.test.ts` 防止再有 Tag 用 `up`／`down` 表示状态）。

**真正没修的**

- 平板宽度（容器窄于各列的最小宽度）下，历史委托表格会藏掉「已成交、均价、手续费、编号」这几个次要列，卡片里有；表头没有提示「更多列在导出里」。原因：藏列是按容器宽度动态的，加提示要让表格组件知道藏了哪些列，改动大于收益，留给资产包。
- 手机宽度下句子里的行内链接（忘记密码、去注册）与行情页表格行里的合约名链接，可点击区域不足 44 像素（整行可点，只是链接文字本身小）。
- 首屏重复取 1 分钟 K 线：行情条的最新价打底只取最后一根（`limit=1`，市场数据合同：不带时间参数时取最新的 `limit` 根），K 线图自己另取一页，所以首屏有两次 1 分钟 K 线请求；等行情包把最新价改成从 K 线图的数据里取，可以并成一次。
- 控制台里预期的 404（`/api/v1/balance`、`positions`、`risk-params`、`ledger`、`api-keys`、`market/ticker`）：单进程后端没有这些接口，页面已按 7.4 降级；e2e 的放行登记只放前四个与已有的行情三个。

**自动检查的原始数据**在 scratchpad 的 `walk/report-all.json`（不进仓库）。

## 16. 两步验证：与后端对齐的待办与扩展点

- **otpauth 地址的 issuer 与账户标签（待回写后端）**：`POST auth/totp/enroll` 的 `uri` 是**服务端给的**（合同示例 `otpauth://totp/Matching:alice?secret=…&issuer=Matching`），前端只用它画二维码、不改写，
  所以 Google Authenticator 里显示什么由后端决定。要让它显示站名与用户名（`BRAND.name` 作 issuer、标签「站名:用户名」，路径前缀与 `issuer` 参数一致，URL 编码），
  需要后端把 issuer 做成可配置并与前端 `shared/brand.ts` 的站名一致；现在合同里写死的是 `Matching`。位数、周期、算法也没有单独的应答字段：
  界面只在 `uri` 里带了 `digits`、`period` 时才显示数值，否则只写「基于时间（TOTP）」这句通用说明。
- **其他 2FA 方式的扩展点**：安全中心今天只有「身分验证器 App」一种方式，没有为通行密钥、手机验证做占位行（后端没有，宁缺勿假）。将来加方式时：
  登录第二步（`Login.tsx` 的 `mfa` 视图）按 `mfa_types`（第一步 401/2016 的 `data` 里已经带这个字段，目前只认 `totp`）选择输入方式；
  安全中心在 `Security.tsx` 的设置行列表里加一行，对话框放 `TwoStep.tsx` 同级的新文件；文案命名空间照 `totp.*` 的写法另起一组。
