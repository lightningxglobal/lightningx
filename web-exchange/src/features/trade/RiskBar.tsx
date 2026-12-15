import {rust} from '../../api/rust/http'
// 右下账户风险条（规划 5.2）：权益、已用保证金、可用、保证金率与风险状态；单进程后端没有账户读口时按 7.4 降级显示「—」。
// 保证金率 = 维持保证金 ÷ 权益（越高越危险，≥100% 即强平，account.md）。
import { useTranslation } from 'react-i18next'
import type { AssetBalance, Dec, RiskRow } from '../../api/accountRead'
import type { SymbolInfo } from '../../api/types'
import { formatPercent } from '../../shared/format/number'
import { Notice, Num, Panel, READY, Tag, type DataState } from '../../shared/ui'
import { useSymbolAccount } from './symbolContext'
import { useTradeData } from './tradeData'

/** 保证金率的分级线（百分点）：达到 WARN_AT 变黄、达到 DANGER_AT 变红。界面取舍，不是风控口径；强平与否以服务端的 risk_state 为准。 */
const WARN_AT = 50n
const DANGER_AT = 80n

export type RiskLevel = 'ok' | 'warn' | 'danger'

/** 保证金率换成百分点（向下取整），不经过 number。 */
export function ratioPercent(r: Dec): bigint {
  return (r.value * 100n) / 10n ** BigInt(r.scale)
}

export function riskLevel(row: RiskRow | null, liquidating: boolean): RiskLevel {
  if (liquidating || row?.riskState === 'liquidate') return 'danger'
  if (row === null || row.marginRatio === null) return 'ok'
  const pct = ratioPercent(row.marginRatio)
  return pct >= DANGER_AT ? 'danger' : pct >= WARN_AT ? 'warn' : 'ok'
}

/** 比例显示：大于 0 但截断后显示为 0.00% 时写 `<0.01%`（避免看起来像零）；恰为 0 仍是 0.00%。 */
export function formatRatio(r: Dec): string {
  const text = formatPercent(r.value, r.scale)
  return r.value > 0n && ratioPercent100(r) === 0n ? '<0.01%' : text
}
/** 比例的万分点（向下取整，不经过 number）：0 表示显示成 0.00% 的量级。 */
function ratioPercent100(r: Dec): bigint {
  return (r.value * 10000n) / 10n ** BigInt(r.scale)
}

/**
 * 已用保证金 = 全仓持仓初始保证金（风险行 crossInitial）+ 挂单占用（资产行 trading.reserved）+ 逐仓保证金（trading.positionMargin）。
 * 不能用 权益 − 可用 反推：有浮盈时权益里多出的浮盈、free 的截断都会被误当成占用。
 * 后端 position_margin 是必填键（accountdata.go 无 omitempty，解析也要求存在），没有逐仓仓位时是 0，不是缺失；
 * 风险行或资产行缺失则返回 null，界面显示「—」。三项按最大 scale 对齐，合计恒等于三项之和。
 */
export function marginUsed(row: RiskRow | null, asset: AssetBalance | null): { used: Dec; positions: Dec; orders: Dec; isolated: Dec } | null {
  if (row === null || asset === null) return null
  const parts = [row.crossInitial, asset.trading.reserved, asset.trading.positionMargin]
  const scale = Math.max(...parts.map((d) => d.scale))
  const [positions, orders, isolated] = parts.map((d): Dec => ({ value: d.value * 10n ** BigInt(scale - d.scale), scale })) as [Dec, Dec, Dec]
  return { used: { value: positions.value + orders.value + isolated.value, scale }, positions, orders, isolated }
}

export function RiskBar({ sym }: { sym: SymbolInfo }) {
  const { t } = useTranslation('trade')
  const { t: tc } = useTranslation()
  const data = useTradeData()
  const acct = useSymbolAccount(sym)
  const view = data.balance.data
  const trading=rust?view?.assets.find(a=>a.asset===acct.asset)?.trading:undefined
  const row = acct.riskRow
  const money = (d: Dec | null): string | null => (d === null ? null : acct.money(d))
  const liquidating = view?.liquidating === true
  const level = riskLevel(row, liquidating)
  // 没有账户读口（7.4）：不换成整块「未开启」，保留版面、数值显示「—」并说明
  const unavailable = data.balance.state.kind === 'unavailable'
  const state: DataState = unavailable ? READY : data.balance.state
  const ratio = row?.marginRatio ?? null
  const pct = ratio === null ? null : ratioPercent(ratio)
  const used = marginUsed(row, view?.assets.find((a) => a.asset === acct.asset) ?? null)
  const barPct = pct === null ? '0' : (pct > 100n ? 100n : pct).toString()

  return (
    <Panel
      title={t('risk.title')}
      state={state}
      className={`trade-risk-panel trade-risk-${level}`}
      data-testid="risk-slot"
      actions={view?.stale === true ? <Tag tone="warn">{t('risk.stale')}</Tag> : level === 'danger' ? <Tag tone="danger">{t('risk.dangerTag')}</Tag> : level === 'warn' ? <Tag tone="warn">{t('risk.warnTag')}</Tag> : undefined}
    >
      {liquidating && <Notice kind="danger">{t('risk.liquidating')}</Notice>}
      {row?.riskState === 'unknown' && <Notice kind="warn">{t('risk.unknown')}</Notice>}
      <dl className="trade-risk-grid">
        <div><dt>{t('risk.equity')}</dt><dd><Num value={money(row?.crossEquity ?? trading?.marginBalance ?? null)} /></dd></div>
        <div><dt>{t('risk.available')}</dt><dd><Num value={money(row?.free ?? trading?.available ?? null)} /></dd></div>
        <div><dt>{t('risk.used')}</dt><dd><Num value={money(used?.used ?? trading?.positionMargin ?? null)} /></dd></div>
        <div><dt>{t('risk.upl')}</dt><dd><Num signed value={money(row?.crossUpl ?? trading?.unrealizedPnl ?? null)} /></dd></div>
      </dl>
      {used !== null && <p className="trade-hint" data-testid="risk-used-split">{t(used.isolated.value === 0n ? 'risk.usedSplit' : 'risk.usedSplitIsolated', { positions: money(used.positions), orders: money(used.orders), isolated: money(used.isolated) })}</p>}
      {unavailable && <p className="trade-hint">{t('risk.unavailable')}</p>}
      {!unavailable && view !== null && !trading && row === null && <p className="trade-hint">{t('risk.noRow', { asset: acct.asset })}</p>}
      {!unavailable && (
        <div className="trade-ratio">
          <div className="trade-ratio-head">
            <span>{t('risk.ratio')}</span>
            <span className="num">{ratio === null ? tc('state.dash') : formatRatio(ratio)}</span>
          </div>
          <progress className="trade-ratio-bar" max={100} value={barPct} aria-label={t('risk.ratio')} />
        </div>
      )}
    </Panel>
  )
}
