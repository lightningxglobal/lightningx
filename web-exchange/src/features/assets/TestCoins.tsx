// 资产页的测试币申请：点一下申请（真端点），被限流（429／3014）时按「下次可申请」倒计时，倒计时结束前按钮不可用、到点自动恢复。
// 同一次申请的重试（结果不确定：9003、没拿到信封）复用同一个幂等键；有了明确答复（成功、被限流、被拒）就换新键。
// 数量是字符串解成的定点数，不经过 number；服务端的 err_msg 不显示，按错误码给本站文案。
// 没开测试币（404/1017）时本块显示「本环境未开启此功能」，不影响页面其余部分。
import { useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { listTestCoins, requestTestCoins, type TestCoin } from '../../api/testcoins'
import { useRemote } from '../../app/data/useRemote'
import { isNotEnabled, useCapability, withCapability } from '../../shared/errors/capability'
import { codeOf, envelopeOf, isRateLimited, isTemporarilyUnavailable, newIdempotencyKey } from '../../shared/errors/errors'
import { useAsyncAction } from '../../shared/hooks/useAsyncAction'
import { Button, ErrorNotice, LocalTime, Notice, StateView, Tag, UnavailableState, type Tone } from '../../shared/ui'
import { amount } from './format'

const TONE: Record<TestCoin['status'], Tone> = { pending: 'warn', applied: 'ok', failed: 'danger' }
/** 被限流但服务端没给等待时间时的兜底（毫秒）。 */
const FALLBACK_WAIT_MS = 1000n

/** 到 deadline（纪元毫秒）还剩多久：每秒走一次，最后一秒走得更密，到点就清掉。deadline 为 null 时是 0。 */
function useRemaining(deadline: bigint | null, onElapsed: () => void): bigint {
  const [now, setNow] = useState(() => BigInt(Date.now()))
  const elapsed = useRef(onElapsed)
  elapsed.current = onElapsed
  useEffect(() => {
    if (deadline === null) return
    let timer: ReturnType<typeof setTimeout> | undefined
    const tick = () => {
      const t = BigInt(Date.now())
      setNow(t)
      if (t >= deadline) {
        elapsed.current()
        return
      }
      timer = setTimeout(tick, deadline - t > 1000n ? 1000 : 100)
    }
    tick()
    return () => clearTimeout(timer)
  }, [deadline])
  return deadline === null || now >= deadline ? 0n : deadline - now
}

/** 毫秒 → mm:ss（向上取整到秒），纯 bigint。 */
export function formatCountdown(ms: bigint): string {
  const secs = (ms + 999n) / 1000n
  return `${(secs / 60n).toString().padStart(2, '0')}:${(secs % 60n).toString().padStart(2, '0')}`
}

export function TestCoinsCard({ token, refreshKey, onApplied }: {
  token: string
  /** 变了就重取记录（余额推送让 pending 变成 applied）。 */
  refreshKey: unknown
  /** 这次申请有了结果之后（让页面重取余额）。 */
  onApplied: () => void
}) {
  const { t } = useTranslation('assets')
  const capability = useCapability('test-coins')
  const records = useRemote(() => listTestCoins(token), [token], { capability: 'test-coins' })
  const { reload } = records
  // refreshKey 变了（余额推送）：重取记录但保留旧的，别让列表闪成加载态——放进 useRemote 的依赖里会清掉旧数据
  const firstKey = useRef(true)
  useEffect(() => {
    if (firstKey.current) {
      firstKey.current = false
      return
    }
    reload()
  }, [refreshKey, reload])
  const [result, setResult] = useState<TestCoin | null>(null)
  const [failure, setFailure] = useState<unknown>(null)
  const [deadline, setDeadline] = useState<bigint | null>(null)
  const key = useRef<string | null>(null)
  const remaining = useRemaining(deadline, () => setDeadline(null))
  const limited = remaining > 0n

  const [ask, pending] = useAsyncAction(async () => {
    setFailure(null)
    setResult(null)
    key.current ??= newIdempotencyKey()
    try {
      const r = await withCapability('test-coins', () => requestTestCoins(token, key.current ?? ''))
      key.current = null
      setResult(r)
      reload()
      onApplied()
    } catch (e) {
      // 结果不确定（暂时不可用、没拿到信封）：留着这个键，重试时服务端按同一个键给出已存在的那条
      const unknownOutcome = isTemporarilyUnavailable(e) || envelopeOf(e) === null
      if (!unknownOutcome) key.current = null
      if (isRateLimited(e)) {
        const wait = envelopeOf(e)?.retryAfterMs ?? 0n
        setDeadline(BigInt(Date.now()) + (wait > 0n ? wait : FALLBACK_WAIT_MS))
        return
      }
      setFailure(e)
    }
  })

  if (capability === 'unavailable' || records.state.kind === 'unavailable' || (failure !== null && isNotEnabled(failure))) {
    return (
      <section className="ui-card as-coins" aria-label={t('testCoins.title')} data-testid="test-coins">
        <div className="as-coins-head"><h2>{t('testCoins.title')}</h2></div>
        <UnavailableState />
      </section>
    )
  }

  const reasonText = (c: TestCoin) => t(`testCoins.reason.${c.rejectReason ?? 'not_executed'}`)
  return (
    <section className="ui-card as-coins" aria-label={t('testCoins.title')} data-testid="test-coins">
      <div className="as-coins-head">
        <div>
          <h2>{t('testCoins.title')}</h2>
          <p className="muted">{t('testCoins.description')}</p>
        </div>
        <div className="as-coins-action">
          <Button variant="primary" loading={pending} disabled={limited} onClick={() => void ask()}>{t('testCoins.request')}</Button>
          {limited && <span role="timer" className="num muted as-coins-timer">{t('testCoins.countdown', { time: formatCountdown(remaining) })}</span>}
        </div>
      </div>
      {result?.status === 'applied' && <Notice kind="success">{t('testCoins.result.applied', { amount: amount(result.amount), asset: result.asset })}</Notice>}
      {result?.status === 'pending' && <Notice kind="info">{t('testCoins.result.pending')}</Notice>}
      {result?.status === 'failed' && <Notice kind="danger">{t('testCoins.result.failed', { reason: reasonText(result) })}</Notice>}
      {failure !== null && <ErrorNotice error={failure} {...(codeOf(failure) === 1001 ? { scenario: t('testCoins.error.rejected') } : {})} />}
      <div className="as-coins-recent">
        <h3>{t('testCoins.recent')}</h3>
        <StateView state={records.state.kind === 'ready' && (records.data ?? []).length === 0 ? { kind: 'empty', message: t('testCoins.empty') } : records.state} skeletonRows={2}>
          <ul className="as-coins-list" aria-label={t('testCoins.list')}>
            {(records.data ?? []).slice(0, 5).map((c) => (
              <li key={c.requestId}>
                <LocalTime tsNs={c.createdAtNs} />
                <span className="num">{amount(c.amount)} {c.asset}</span>
                <Tag tone={TONE[c.status]}>{t(`testCoins.status.${c.status}`)}</Tag>
                {c.status === 'failed' && <span className="muted">{reasonText(c)}</span>}
              </li>
            ))}
          </ul>
        </StateView>
      </div>
    </section>
  )
}
