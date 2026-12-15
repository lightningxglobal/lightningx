import {rust} from '../../api/rust/http'
import {useAccountUpdates} from '../../app/rust/Account'
// /assets：资产总览。顶部是所选币种的总权益、可用、已用保证金、未实现盈亏与资金分布；下面是各币种余额表（手机是卡片）。
// 数字都来自 GET balance（金额不经过 number）；有 account 频道的帧就整体替换（7.2：帧自带完整视图）。
// 今天没有能把各币种折成同一计价币的价格读口，所以总览按币种分别算、不跨币种求和（页面上明说）。
// 常驻开发站另外提供测试入金。
import { useRef, useState, type ReactNode } from 'react'
import { useTranslation } from 'react-i18next'
import { Link } from 'react-router'
import { accountFrameFromWire, getBalance, isOlderView, type AssetBalance, type BalanceView, type Dec, type RiskRow } from '../../api/accountRead'
import { useCurrentAccount } from '../../app/account/CurrentAccount'
import { useRemote } from '../../app/data/useRemote'
import { PATHS } from '../../app/paths'
import { useChannels, usePrivateStream } from '../../app/streams/Streams'
import { usePageTitle } from '../../shared/hooks/usePageTitle'
import { setPref, usePref } from '../../shared/prefs/prefs'
import { Button, Checkbox, Notice, PageLayout, StateView, Tabs, Tag, type Tone } from '../../shared/ui'
import { amount, MASK, useAmountMask } from './format'
import { RecordList, type RecordColumn } from './HistoryParts'
import { TestCoinsCard } from './TestCoins'
import { TransferDialog, type TransferAsset } from './TransferDialog'
import './assets.css'

const RISK_TONE: Record<string, Tone> = { unknown: 'warn', no_exposure: 'neutral', healthy: 'ok', liquidate: 'danger' }

interface Row {
  a: AssetBalance
  risk: RiskRow | undefined
  /** 交易账户可用：缺标记价时拿不准，是 null（显示「—」），不是 0。 */
  tradingFree: Dec | null
}

const max0 = (d: Dec): Dec => (d.value < 0n ? { ...d, value: 0n } : d)

function rowOf(a: AssetBalance, risks: readonly RiskRow[]): Row {
  const risk = risks.find((r) => r.asset === a.asset)
  // 可用 = risk[该资产].free；没有 risk 行取交易账户可用的正数部分；risk_state 为 unknown 时 free 被置 0，要提示而不是显示 0
  const tradingFree = risk === undefined ? max0(a.trading.available) : risk.riskState === 'unknown' ? null : risk.free
  return { a, risk, tradingFree }
}

/** 一位小数的百分比；两端都是 0 时没有分布可说。 */
function share(part: bigint, all: bigint): string | null {
  if (all <= 0n) return null
  const tenths = (part < 0n ? 0n : part) * 1000n / all
  return `${(tenths / 10n).toString()}.${(tenths % 10n).toString()}%`
}

export function AssetsPage() {
  const { t } = useTranslation('assets')
  const { t: tc } = useTranslation()
  usePageTitle(t('title.assets'))
  const account = useCurrentAccount()
  const token = account?.token ?? null
  const { hidden } = useAmountMask()
  const hideSmall = usePref('hideSmallBalances') === true
  // 当前显示的视图与「读后写」下界：HTTP 取回的结果与推送帧走同一个新旧比较，旧的不许盖掉新的
  const viewRef = useRef<BalanceView | null>(null)
  const minRef = useRef<{ acctSeq: bigint; incarnation: bigint } | null>(null)
  const balance = useRemote(
    token === null ? null : async () => {
      const fetched = await getBalance(token, minRef.current ?? undefined)
      const cur = viewRef.current
      return cur !== null && isOlderView(fetched, cur) ? cur : fetched
    },
    [token],
    { capability: 'accounts' },
  )
  const { setData, reload } = balance
  useAccountUpdates(balance.reload)
  const view = balance.data
  viewRef.current = view
  const [picked, setPicked] = useState<string | null>(null)
  const [transferFor, setTransferFor] = useState<string | null>(null)

  const stream = usePrivateStream()
  useChannels(stream, token === null ? [] : ['account'], {
    onRaw: (raw) => {
      let frame
      try {
        frame = accountFrameFromWire(raw)
      } catch {
        reload() // 解不开的帧：别信它，按查询为准
        return
      }
      if (frame === null) return
      const { view: v } = frame
      if (v.assets === null || v.risk === null) return // 估值出错的帧不带 risk 与 assets：保留旧视图
      const next: BalanceView = { ...v, assets: v.assets, risk: v.risk }
      // 新旧按 (incarnation, acct_seq)：代号大者新；同代号只丢更旧的（相同 acct_seq 是标记价刷新，要收）；resync 帧无条件整体替换
      setData((prev) => (frame.kind === 'resync' || prev === null || !isOlderView(next, prev) ? next : prev))
    },
    onOpen: ({ reconnect }) => { if (reconnect) reload() },
  })

  const rows = view === null ? [] : view.assets.map((a) => rowOf(a, view.risk))
  const traded = rows.filter((r) => r.a.total.value !== 0n || r.a.funding.total.value !== 0n)
  const selected = rows.find((r) => r.a.asset === picked) ?? traded.find((r) => r.a.asset === 'USDT') ?? traded[0] ?? rows[0]
  const listed = hideSmall ? traded : rows
  const transferAssets: TransferAsset[] = rows.map((r) => ({ asset: r.a.asset, fundingAvailable: r.a.funding.available, tradingFree: r.a.trading.transferable ?? r.tradingFree }))

  /** 金额文字；隐藏金额时是圆点，读屏读作「已隐藏」，不把圆点一个个念出来。 */
  const money = (d: Dec | null, signed = false): ReactNode => {
    if (d === null) return tc('state.dash')
    if (hidden) return <span role="img" aria-label={t('assets.hiddenValue')}>{MASK}</span>
    return signed && d.value > 0n ? `+${amount(d)}` : amount(d)
  }
  const dash = <span className="num faint" title={t('assets.stat.noMark')}>{tc('state.dash')}</span>

  const columns: RecordColumn<Row>[] = [
    { key: 'asset', header: t('assets.table.asset'), render: (r) => <strong>{r.a.asset}</strong> },
    {
      key: 'funding',
      header: t('assets.table.funding'),
      numeric: true,
      render: (r) => (
        <>
          {money(r.a.funding.available)}
          {r.a.funding.restricted.value !== 0n && <small className="muted as-sub">{t('assets.table.restricted')} {money(r.a.funding.restricted)}</small>}
        </>
      ),
    },
    { key: 'trading', header: t('assets.table.trading'), numeric: true, render: (r) => (r.tradingFree === null ? <span className="num faint" title={t('assets.risk.unknown')}>{tc('state.dash')}</span> : money(r.tradingFree)) },
    { key: 'frozen', minWidth: 740, header: t('assets.table.frozen'), numeric: true, render: (r) => money(r.a.trading.frozen) },
    // 权益 = 资金账户合计 + 保证金余额；缺标记价时合同里它不出现，显示「—」，不拿现金合计顶替
    { key: 'equity', header: t('assets.table.equity'), numeric: true, render: (r) => (r.a.equity === null ? dash : money(r.a.equity)) },
    { key: 'act', header: t('assets.table.actions'), align: 'right', render: (r) => <Button size="sm" onClick={() => setTransferFor(r.a.asset)}>{t('assets.transferButton')}</Button> },
  ]

  const sel = selected
  const fundingTotal = sel?.a.funding.total.value ?? 0n
  // 分布条：资金账户合计 : 交易账户（保证金余额，缺标记价时用现金）
  const tradingDec: Dec | null = sel === undefined ? null : sel.a.trading.marginBalance ?? sel.a.trading.walletBalance
  const tradingValue = tradingDec?.value ?? 0n
  const fundingShare = share(fundingTotal, fundingTotal + (tradingValue < 0n ? 0n : tradingValue))
  const flex = (v: bigint) => ({ flexGrow: (v < 0n ? 0n : v).toString() })
  const fundingFlex = flex(fundingTotal)
  const tradingFlex = flex(tradingValue)

  return (
    <PageLayout
      title={t('assets.heading')}
      description={t('assets.description')}
      actions={(
        <>
          <Button variant="ghost" aria-pressed={hidden} onClick={() => setPref('hideAmounts', !hidden)}>{t('assets.hideAmounts')}</Button>
          <Link className="ui-btn ui-btn-default ui-btn-md" to={PATHS.futuresPnl}>{tc('nav.futuresPnl')}</Link>
          <Link className="ui-btn ui-btn-default ui-btn-md" to={PATHS.historyLedger}>{tc('nav.historyLedger')}</Link>
          <Button variant="primary" disabled={view === null || rows.length === 0} onClick={() => setTransferFor(sel?.a.asset ?? '')}>{t('assets.transferButton')}</Button>
        </>
      )}
    >
      <div className="as-root" data-testid="assets-page">
        <StateView state={balance.state.kind === 'ready' && rows.length === 0 ? { kind: 'empty', message: t('assets.empty') } : balance.state} skeletonRows={6}>
          {view?.stale === true && <Notice kind="warn">{t('assets.stale')}</Notice>}
          {sel !== undefined && (
            <section className="ui-card as-hero" aria-label={t('assets.heading')}>
              <div className="as-hero-top">
                <Tabs
                  variant="segment"
                  label={t('assets.pickAsset')}
                  value={sel.a.asset}
                  onChange={setPicked}
                  items={(traded.length === 0 ? [sel] : traded).map((r) => ({ value: r.a.asset, label: r.a.asset }))}
                />
                <div className="as-risk">
                  <span className="muted">{t('assets.risk.label')}</span>
                  <Tag tone={RISK_TONE[sel.a.trading.riskState] ?? 'neutral'}>{view?.status[0] && rust && sel.a.trading.riskState === 'unknown' && !view.stale ? view.status[0] : t(`assets.risk.${sel.a.trading.riskState}`)}</Tag>
                </div>
              </div>
              <div className="as-hero-main">
                <div className="as-equity">
                  <span className="as-label muted">{t('assets.stat.equity')}</span>
                  <strong className="as-big num" title={t('assets.stat.equityHint')}>
                    {sel.a.equity === null ? tc('state.dash') : money(sel.a.equity)} <small>{sel.a.asset}</small>
                  </strong>
                  <span className="as-cash muted" title={t('assets.stat.cashHint')}>{t('assets.stat.cash')} <span className="num">{money(sel.a.total)}</span> {sel.a.asset}</span>
                </div>
                <dl className="as-stats">
                  <div title={t('assets.stat.availableHint')}>
                    <dt className="muted">{t('assets.stat.available')}</dt>
                    <dd className="num">{sel.tradingFree === null ? tc('state.dash') : money(sel.tradingFree)}</dd>
                  </div>
                  <div title={t('assets.stat.marginHint')}>
                    <dt className="muted">{t('assets.stat.margin')}</dt>
                    <dd className="num">{sel.a.trading.crossUsed === null ? tc('state.dash') : money(sel.a.trading.crossUsed)}</dd>
                  </div>
                  <div title={t('assets.stat.uplHint')}>
                    <dt className="muted">{t('assets.stat.upl')}</dt>
                    <dd className={`num ${sel.a.trading.unrealizedPnl === null || hidden ? '' : sel.a.trading.unrealizedPnl.value > 0n ? 'up' : sel.a.trading.unrealizedPnl.value < 0n ? 'down' : ''}`}>{money(sel.a.trading.unrealizedPnl, true)}</dd>
                  </div>
                </dl>
              </div>
              {sel.a.equity === null && <Notice kind="warn">{t('assets.stat.noMark')}</Notice>}
              <div className="as-split" role="img" aria-label={`${t('assets.split.title')}: ${t('assets.split.funding')} ${fundingShare ?? tc('state.dash')}`}>
                <div className="as-split-bar" aria-hidden="true">
                  <span className="as-seg-funding" style={fundingFlex} />
                  <span className="as-seg-trading" style={tradingFlex} />
                </div>
                <div className="as-split-legend">
                  <span><i className="as-dot as-seg-funding" />{t('assets.split.funding')} <b className="num">{money(sel.a.funding.total)}</b></span>
                  <span><i className="as-dot as-seg-trading" />{t('assets.split.trading')} <b className="num">{money(tradingDec)}</b></span>
                </div>
              </div>
            </section>
          )}
          <section className="ui-card" aria-label={t('assets.table.title')}>
            <div className="as-table-head">
              <h2>{t('assets.table.title')}</h2>
              <Checkbox label={t('assets.hideSmall')} checked={hideSmall} onChange={(v) => setPref('hideSmallBalances', v)} />
            </div>
            <RecordList
              label={t('assets.table.label')}
              columns={columns}
              rows={listed}
              rowKey={(r) => r.a.asset}
              state={{ kind: 'ready' }}
              emptyMessage={t('assets.empty')}
              card={(r) => ({
                title: r.a.asset,
                time: <Button size="sm" onClick={() => setTransferFor(r.a.asset)}>{t('assets.transferButton')}</Button>,
                fields: [
                  { label: t('assets.table.equity'), value: r.a.equity === null ? dash : money(r.a.equity) },
                  { label: t('assets.table.funding'), value: money(r.a.funding.available) },
                  { label: t('assets.table.trading'), value: r.tradingFree === null ? tc('state.dash') : money(r.tradingFree) },
                  { label: t('assets.table.frozen'), value: money(r.a.trading.frozen) },
                ],
              })}
            />
          </section>
        </StateView>
        {/* 测试币块不放进上面的状态里：全新账户还没有余额（页面显示「没有余额」）时正是要来申请 */}
        {account !== null && <TestCoinsCard key={account.token} token={account.token} refreshKey={view?.acctSeq} onApplied={reload} />}
      </div>
      {token !== null && transferFor !== null && (
        <TransferDialog
          open
          onOpenChange={(o) => { if (!o) setTransferFor(null) }}
          assets={transferAssets}
          initialAsset={transferFor}
          token={token}
          onDone={(acctSeq) => {
            // 读后写：带上这次划转的水位重取，读到包含它的状态（部署了资金发送方时应答没有水位，直接重取）
            if (acctSeq !== null) minRef.current = { acctSeq, incarnation: viewRef.current?.incarnation ?? 0n }
            reload()
          }}
        />
      )}
    </PageLayout>
  )
}
