// 下单额度（下单、单笔撤单、全撤共用一份，10 秒与 60 秒窗口，计数按用户（同一用户的全部账户合计），上限取当前账户的等级，超出得 429/3014）。
// 数值与服务端的拒绝判定同源，`used` 是估计值；读取不计数，但受私有读取限流，所以这里只在自己下单、撤单之后重读，
// 以及某个窗口用完后到它恢复的那一刻重读一次，不做定时轮询。读不到就写「读取失败」，不当成 0 也不当成没有限制。
import { useEffect } from 'react'
import { useTranslation } from 'react-i18next'
import type { OrderQuota } from '../../api/quota'
import { useCapability } from '../../shared/errors/capability'
import { Button, Skeleton, Tag } from '../../shared/ui'
import { useTradeData } from './tradeData'

/** 用完的窗口恢复前最多等多久再重读（毫秒）：滑动窗口到点后额度是逐步恢复的，重读一次看当时的值即可。 */
const MAX_WAIT_MS = 60_000

const seconds = (ms: number): string => String(Math.max(1, Math.ceil(ms / 1000)))

/** 用完的窗口里恢复最晚的那个：下一笔在它恢复之前会被拒。没有用完的窗口返回 null。 */
export function exhaustedWait(q: OrderQuota): number | null {
  const waits = q.windows.filter((w) => w.remaining === 0).map((w) => w.resetMs)
  return waits.length === 0 ? null : Math.max(...waits)
}

export function OrderQuotaLine() {
  const { t } = useTranslation('trade')
  const { t: tc } = useTranslation()
  const { orderQuota } = useTradeData()
  const capability = useCapability('order-quota')
  const quota = orderQuota.data
  const wait = quota === null ? null : exhaustedWait(quota)
  const { reload } = orderQuota
  // 用完之后到恢复的那一刻重读一次（一次性的定时器，不是轮询）
  useEffect(() => {
    if (wait === null) return
    const timer = setTimeout(reload, Math.min(wait + 200, MAX_WAIT_MS))
    return () => clearTimeout(timer)
  }, [wait, quota, reload])

  if (capability === 'unavailable') return null
  if (orderQuota.state.kind === 'loading' && quota === null) return <div className="trade-quota" aria-busy="true"><Skeleton rows={1} /></div>
  if (orderQuota.state.kind === 'error' && quota === null) {
    return (
      <div className="trade-quota" data-testid="order-quota">
        <span className="trade-hint">{t('quota.readFailed')}</span>
        <Button size="sm" variant="ghost" onClick={reload}>{tc('action.retry')}</Button>
      </div>
    )
  }
  if (quota === null) return null
  const stale = orderQuota.state.kind === 'error' // 重读失败：留着上一份并说明
  return (
    <div className="trade-quota" data-testid="order-quota" aria-label={t('quota.title')} role="group">
      {quota.windows.length === 0 ? (
        <span className="trade-hint">{t('quota.none')}</span>
      ) : (
        <ul className="trade-quota-list">
          {quota.windows.map((w) => (
            <li key={w.windowMs} className={w.remaining === 0 ? 'trade-quota-out' : undefined}>
              <span>{t('quota.window', { seconds: String(Math.trunc(w.windowMs / 1000)) })}</span>
              <span className="num">{t('quota.usage', { remaining: String(w.remaining), limit: String(w.limit) })}</span>
            </li>
          ))}
        </ul>
      )}
      {wait !== null && <Tag tone="warn">{t('quota.exhausted', { seconds: seconds(wait) })}</Tag>}
      {stale && (
        <span className="trade-hint" role="status">
          {t('quota.readFailed')}
          <Button size="sm" variant="ghost" onClick={reload}>{tc('action.retry')}</Button>
        </span>
      )}
    </div>
  )
}
