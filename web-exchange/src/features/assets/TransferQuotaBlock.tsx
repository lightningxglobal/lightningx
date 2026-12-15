// 划转窗口里的「今日划入额度」（契约：openapi 的 getTransferQuota，只对资金→交易方向有意义，只读）。
// remaining 只是每日上限这一项的余量，不保证这笔划转会被受理（余额、账户状态、强平、暂停不在内）；as_of_seq 表示读数可能稍落后。
// 读失败就写「读取失败」并给手动重试，不当成 0 或「没有限制」；也不自动重发（网关不重发，页面也不重发）。
// 这个部署没有这个读口（路径没注册）时退回「有上限、超限会告知」的总说明，不当成错误。
import { useEffect } from 'react'
import { useTranslation } from 'react-i18next'
import type { Dec } from '../../api/accountRead'
import { getTransferQuota } from '../../api/quota'
import { useRemote } from '../../app/data/useRemote'
import { formatAmount } from '../../shared/format/number'
import { Button, LocalTime, Notice, Skeleton } from '../../shared/ui'

/** 把两个小数位可能不同的定点数换到同一位数再比较（只做整数运算）。 */
export function exceeds(amount: Dec, remaining: Dec): boolean {
  const scale = Math.max(amount.scale, remaining.scale)
  const up = (d: Dec) => d.value * 10n ** BigInt(scale - d.scale)
  return up(amount) > up(remaining)
}

export function TransferQuotaBlock({ token, asset, entering, refresh }: {
  token: string
  asset: string
  /** 正在输入、要划入的金额（按资产精度放大的整数）；没填或不合法是 null。 */
  entering: Dec | null
  /** 每次划转成功后加一：重读额度（用量变了）。 */
  refresh: number
}) {
  const { t } = useTranslation('assets')
  const { t: tc } = useTranslation()
  const q = useRemote(() => getTransferQuota(token, asset), [token, asset], { capability: 'transfer-quota' })
  const { reload } = q
  useEffect(() => { if (refresh > 0) reload() }, [refresh, reload])

  if (q.state.kind === 'unavailable') return <p className="muted as-limits">{t('transfer.limits')}</p>
  if (q.state.kind === 'loading' && q.data === null) return <div className="as-quota" aria-busy="true"><Skeleton rows={1} /></div>
  if (q.data === null) {
    return (
      <div className="as-quota" role="status" data-testid="transfer-quota">
        <span className="muted">{t('transfer.quota.readFailed')}</span>
        <Button size="sm" variant="ghost" onClick={reload}>{tc('action.retry')}</Button>
      </div>
    )
  }
  const d = q.data
  const stale = q.state.kind === 'error'
  return (
    <div className="as-quota" data-testid="transfer-quota">
      {d.status === 'capped' && d.remaining !== null && d.limit !== null && d.used !== null && (
        <>
          <p className="as-limits">
            {t('transfer.quota.remaining', { remaining: formatAmount(d.remaining.value, d.remaining.scale), limit: formatAmount(d.limit.value, d.limit.scale), used: formatAmount(d.used.value, d.used.scale), asset: d.asset })}
          </p>
          <p className="muted as-limits">{t('transfer.quota.resets')} <LocalTime tsNs={d.resetAtNs} showZone /></p>
          {d.remaining.value === 0n && <Notice kind="warn">{t('transfer.quota.exhausted')}</Notice>}
          {entering !== null && d.remaining.value > 0n && exceeds(entering, d.remaining) && <Notice kind="warn">{t('transfer.quota.over')}</Notice>}
        </>
      )}
      {d.status === 'not_configured' && <Notice kind="warn">{t('transfer.quota.notConfigured', { asset: d.asset })}</Notice>}
      {d.status === 'uncapped' && <p className="muted as-limits">{t('transfer.quota.uncapped', { asset: d.asset })}</p>}
      <p className="muted as-limits">{t('transfer.quota.note')}</p>
      {stale && (
        <span className="muted" role="status">
          {t('transfer.quota.readFailed')}
          <Button size="sm" variant="ghost" onClick={reload}>{tc('action.retry')}</Button>
        </span>
      )}
    </div>
  )
}
