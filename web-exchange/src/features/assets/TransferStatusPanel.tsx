// 一笔划入的结果（契约：openapi 的 transfer 应答 TransferStatus 与 getTransferStatus）。
// pending（202）是「结果确认中」，不是失败：不能再提交（同一个单号再提交不会重复划转，但也得不到新结果），按建议间隔读状态接口；
// 读不到结果（9003、网络）也不表示划入失败，继续按间隔读，到请求有效期之后还没有结果就说清楚「结果未知，去看余额与账本」。
// 终态：completed 已完成；not_executed 确定未执行、资金没有变动（按错误码给本站文案，换新单号重新发起）；withdrawn 已撤销；closed 已关闭（确认未执行）。
// 关掉窗口就不再读（页面没有存储，不记这个单号）：结果之后仍会体现在余额与账本里。
import { useCallback, useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { getTransferStatus, type TransferStatus } from '../../api/quota'
import { isNotEnabled } from '../../shared/errors/capability'
import { copyForCode, envelopeOf } from '../../shared/errors/errors'
import { Button, ErrorNotice, LocalTime, Notice, Tag, type Tone } from '../../shared/ui'

const TONE: Record<TransferStatus['status'], Tone> = { pending: 'warn', completed: 'ok', not_executed: 'danger', withdrawn: 'neutral', closed: 'neutral' }
const MIN_POLL_MS = 500
const MAX_POLL_MS = 30_000
const DEFAULT_POLL_MS = 2000
/** 请求有效期之后再等多久还读不到结果，就不再自动读了（毫秒）。 */
const GRACE_MS = 60_000

const clamp = (ms: number): number => Math.min(MAX_POLL_MS, Math.max(MIN_POLL_MS, ms))
/** 毫秒数（bigint）→ 定时器要的 number：先夹在 0 到 MAX_POLL_MS 里，再经 JSON 读成数字（不用 Number()，价量金额的规矩）。 */
const timerMs = (ms: bigint): number => JSON.parse((ms < 0n ? 0n : ms > BigInt(MAX_POLL_MS) ? BigInt(MAX_POLL_MS) : ms).toString()) as number

export function TransferStatusPanel({ token, initial, onFinal, onRetry }: {
  token: string
  initial: TransferStatus
  /** 终态为 completed 时（让页面重取余额）。 */
  onFinal: () => void
  /** 终态不是 completed 时「换新单号重新发起」。 */
  onRetry: () => void
}) {
  const { t } = useTranslation('assets')
  const [status, setStatus] = useState(initial)
  const [readError, setReadError] = useState<unknown>(null)
  const [notFound, setNotFound] = useState(false)
  const [given, setGiven] = useState(false)
  /** 每读完一次（成败都算）加一：用它重新排下一次，不靠状态对象的身份（同样的结果也要接着读）。 */
  const [round, setRound] = useState(0)
  const alive = useRef(true)
  const final = useRef(onFinal)
  final.current = onFinal
  useEffect(() => {
    alive.current = true
    return () => { alive.current = false }
  }, [])

  const read = useCallback(async () => {
    try {
      const next = await getTransferStatus(token, initial.requestId)
      if (!alive.current) return
      setReadError(null)
      setStatus(next)
      if (next.status === 'completed') final.current()
    } catch (e) {
      if (!alive.current) return
      // 从没被受理过（与别人的单号同一个应答）：不再读
      if (isNotEnabled(e)) setNotFound(true)
      else setReadError(e)
    } finally {
      if (alive.current) setRound((n) => n + 1)
    }
  }, [token, initial.requestId])

  // 初始就是 completed（200）：让页面重取余额
  useEffect(() => { if (initial.status === 'completed') final.current() }, [initial.status])

  const pending = status.status === 'pending' && !notFound
  const retryAfter = readError === null ? null : envelopeOf(readError)?.retryAfterMs ?? null
  const delay = readError !== null ? clamp(retryAfter === null || retryAfter === 0n ? DEFAULT_POLL_MS : timerMs(retryAfter)) : clamp(status.pollAfterMs ?? DEFAULT_POLL_MS)
  const deadline = status.validUntilNs === null ? null : status.validUntilNs / 1_000_000n + BigInt(GRACE_MS)
  const timedOut = given
  useEffect(() => {
    if (!pending || timedOut) return
    const timer = setTimeout(() => {
      if (deadline !== null && BigInt(Date.now()) > deadline) setGiven(true)
      else void read()
    }, delay)
    return () => clearTimeout(timer)
  }, [pending, timedOut, delay, deadline, read, round])

  const manual = () => { setGiven(false); void read() }
  const failedCopy = status.errCode === null ? null : copyForCode(status.errCode)

  return (
    <div className="as-status" data-testid="transfer-status" role="status">
      <p className="as-status-line">
        <Tag tone={notFound ? 'danger' : TONE[status.status]}>{notFound ? t('transfer.status.notFound') : t(`transfer.status.${status.status}`)}</Tag>
        {status.validUntilNs !== null && status.status === 'pending' && <span className="muted">{t('transfer.status.validUntil')} <LocalTime tsNs={status.validUntilNs} showZone /></span>}
      </p>
      <p>{notFound ? t('transfer.status.notFoundBody') : t(`transfer.status.body.${status.status}`)}</p>
      {status.status === 'not_executed' && <Notice kind="danger">{failedCopy ?? t('transfer.status.noCode')}</Notice>}
      {readError !== null && pending && (
        <>
          <ErrorNotice error={readError} />
          <p className="muted">{t('transfer.status.readFailedNote')}</p>
        </>
      )}
      {given && <Notice kind="warn">{t('transfer.status.unknownAfterExpiry')}</Notice>}
      {pending && <Button size="sm" onClick={manual}>{t('transfer.status.check')}</Button>}
      {(status.status === 'not_executed' || status.status === 'withdrawn' || status.status === 'closed' || notFound) && <Button variant="primary" onClick={onRetry}>{t('transfer.status.again')}</Button>}
    </div>
  )
}
