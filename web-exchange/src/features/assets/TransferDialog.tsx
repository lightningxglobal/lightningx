// 账户间划转：资金账户 ↔ 交易账户，同一资产。金额是十进制字符串，按资产的小数位校验，不经过 number。
// 单笔上限没有读口，写在总说明里、超限按错误码给本站文案；今日划入额度有读口（transfer-quota，资金→交易方向），见 TransferQuotaBlock。
// 部署了资金发送方时划入可能回「确认中」（202），窗口里改显示它的状态并按间隔读（TransferStatusPanel），不能再提交。
// 两端固定为资金账户与交易账户（交易账户之间不允许转账，DECISIONS §18），没有选择账户的入口。
// 幂等键按「意图」放在模块级（shared/hooks/intentKey.ts）：结果不确定（9001、9003、没拿到信封）之后关窗再开、再填同样的内容，仍用同一把键，
// 不会划两次；内容变了是另一个意图、新键；成功或有了明确答复就落定。确认中（202）的划入保留键，直到读到终态，窗口重开同样内容得到的还是那一笔。重复点击不会发两次。
import { useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import type { Dec } from '../../api/accountRead'
import { transfer, type TransferDirection } from '../../api/transfer'
import { isNotEnabled, withCapability } from '../../shared/errors/capability'
import { codeOf } from '../../shared/errors/errors'
import { formatFixed, parseDecimalInput } from '../../shared/format/fixed'
import { formatAmount, truncateScale } from '../../shared/format/number'
import { intentKey, isUncertain, settleIntent } from '../../shared/hooks/intentKey'
import { useForm } from '../../shared/hooks/useForm'
import type { TransferStatus } from '../../api/quota'
import { Button, Dialog, ErrorNotice, Notice, Select, TextInput, useToast } from '../../shared/ui'
import { TransferQuotaBlock } from './TransferQuotaBlock'
import { TransferStatusPanel } from './TransferStatusPanel'

export interface TransferAsset {
  asset: string
  /** 资金账户可划入的额度。 */
  fundingAvailable: Dec
  /** 交易账户可划出的额度；缺标记价等原因拿不准时是 null（不让划出，按 0 处理）。 */
  tradingFree: Dec | null
}

interface Values { asset: string; direction: TransferDirection; amount: string }
type Errors = Partial<Record<keyof Values, string>>

export function TransferDialog({ open, onOpenChange, assets, initialAsset, token, onDone }: {
  open: boolean
  onOpenChange: (open: boolean) => void
  assets: readonly TransferAsset[]
  initialAsset: string
  token: string
  /** 划转成功之后（让页面带上读后写水位重取余额）。 */
  onDone: (acctSeq: bigint | null) => void
}) {
  const { t } = useTranslation('assets')
  const toast = useToast()
  const [notEnabled, setNotEnabled] = useState(false)
  /** 部署了资金发送方时，划入的结果可能是「确认中」：窗口里显示它的状态并按间隔读，不让用户再提交。 */
  const [pendingStatus, setPendingStatus] = useState<TransferStatus | null>(null)
  /** 确认中的那一笔的意图：读到终态（或用户要重新发起）时才落定。 */
  const pendingIntent = useRef<string | null>(null)
  const [quotaRefresh, setQuotaRefresh] = useState(0)
  const first = assets.find((a) => a.asset === initialAsset) ?? assets[0]
  const form = useForm<Values, Errors>({
    initial: { asset: first?.asset ?? '', direction: 'in', amount: '' },
    validate: (v) => {
      const a = assets.find((x) => x.asset === v.asset)
      if (a === undefined) return { asset: t('transfer.error.format') }
      const parsed = parseDecimalInput(v.amount, scaleOf(a))
      if (!parsed.ok) {
        return { amount: parsed.error === 'EMPTY' ? t('transfer.error.empty') : parsed.error === 'TOO_MANY_DECIMALS' ? t('transfer.error.scale', { scale: String(scaleOf(a)) }) : t('transfer.error.format') }
      }
      if (parsed.value <= 0n) return { amount: t('transfer.error.zero') }
      const max = maxOf(a, v.direction)
      if (parsed.value > max) return { amount: t('transfer.error.over') }
      return {}
    },
    submit: async (v) => {
      const a = assets.find((x) => x.asset === v.asset)
      if (a === undefined) return
      const parsed = parseDecimalInput(v.amount, scaleOf(a))
      if (!parsed.ok) return
      setNotEnabled(false)
      const normalized = formatFixed(parsed.value, scaleOf(a))
      // 意图＝账户（令牌句柄）＋方向＋资产＋金额：内容的任何变化都是另一个意图
      const intent = `transfer|${token}|${v.direction}|${v.asset}|${normalized}`
      try {
        const r = await withCapability('user-command', () => transfer(token, v.direction, v.asset, normalized, intentKey(intent)))
        setQuotaRefresh((n) => n + 1)
        if (r.status !== null && r.status.status !== 'completed') {
          pendingIntent.current = intent // 已受理、结果确认中：键留着，读到终态再落定
          setPendingStatus(r.status)
          return
        }
        settleIntent(intent)
        toast({ kind: 'success', title: r.duplicate ? t('transfer.duplicate') : t('transfer.success', { amount: normalized, asset: v.asset, from: t(v.direction === 'in' ? 'transfer.funding' : 'transfer.trading'), to: t(v.direction === 'in' ? 'transfer.trading' : 'transfer.funding') }) })
        onDone(r.acctSeq)
        onOpenChange(false)
      } catch (e) {
        if (!isUncertain(e)) settleIntent(intent) // 有了明确答复：下一次是新的一次
        if (isNotEnabled(e)) {
          setNotEnabled(true)
          return
        }
        throw e
      }
    },
  })
  const v = form.values
  const a = assets.find((x) => x.asset === v.asset)
  const max = a === undefined ? 0n : maxOf(a, v.direction)
  const scale = a === undefined ? 0 : scaleOf(a)
  const parsedNow = a === undefined ? null : parseDecimalInput(v.amount, scale)
  const entering: Dec | null = a !== undefined && parsedNow !== null && parsedNow.ok && parsedNow.value > 0n ? { value: parsedNow.value, scale } : null
  const scenario = (() => {
    const c = codeOf(form.failure)
    // 3002：划入是超当日累计上限；划出是未过期的划出记录数达系统上限（用户无法马上解决）。1001：超单笔上限或位数超精度
    if (c === 3001) return t('transfer.error.insufficient')
    if (c === 3002) return t(v.direction === 'in' ? 'transfer.error.dailyCap' : 'transfer.error.outLimit')
    if (c === 1001) return t('transfer.error.badRequest')
    // 9003 划出：除了一时繁忙，还可能是账户有持仓而风控此刻无法估值（标记价缺失或过期）；结果未定，不说资金没动
    if (c === 9003 && v.direction === 'out') return t('transfer.error.outUnavailable')
    return undefined
  })()
  const fromKey = v.direction === 'in' ? 'transfer.funding' : 'transfer.trading'
  const toKey = v.direction === 'in' ? 'transfer.trading' : 'transfer.funding'

  return (
    <Dialog open={open} onOpenChange={(o) => { if (!form.pending) onOpenChange(o) }} title={t('transfer.title')} description={t('transfer.description')} locked={form.pending}>
      {pendingStatus !== null ? (
        <TransferStatusPanel
          token={token}
          initial={pendingStatus}
          onFinal={() => {
            if (pendingIntent.current !== null) settleIntent(pendingIntent.current)
            pendingIntent.current = null
            toast({ kind: 'success', title: t('transfer.status.completed') })
            setQuotaRefresh((n) => n + 1)
            onDone(null)
          }}
          onRetry={() => {
            if (pendingIntent.current !== null) settleIntent(pendingIntent.current) // 重新发起要新单号
            pendingIntent.current = null
            setPendingStatus(null)
            form.reset()
          }}
        />
      ) : (
      <form className="as-transfer" onSubmit={form.onSubmit} noValidate>
        <Select label={t('transfer.asset')} value={v.asset} onChange={(asset) => form.set({ asset, amount: '' })} options={assets.map((x) => ({ value: x.asset, label: x.asset }))} />
        <div className="as-route" aria-label={`${t('transfer.from')} ${t(fromKey)} ${t('transfer.to')} ${t(toKey)}`}>
          <div><span className="muted">{t('transfer.from')}</span><strong>{t(fromKey)}</strong></div>
          <Button variant="ghost" size="sm" onClick={() => form.set({ direction: v.direction === 'in' ? 'out' : 'in', amount: '' })}>{t('transfer.swap')}</Button>
          <div><span className="muted">{t('transfer.to')}</span><strong>{t(toKey)}</strong></div>
        </div>
        <TextInput
          label={t('transfer.amount')}
          inputMode="decimal"
          autoComplete="off"
          numeric
          suffix={(
            <>
              <span>{v.asset}</span>
              <Button size="sm" variant="ghost" onClick={() => form.set({ amount: formatFixed(max, scale) })} disabled={max <= 0n}>{t('transfer.max')}</Button>
            </>
          )}
          value={v.amount}
          onChange={(e) => form.set({ amount: e.target.value })}
          {...(form.showErrors && form.errors.amount !== undefined ? { error: form.errors.amount } : {})}
          hint={t(v.direction === 'in' ? 'transfer.availableIn' : 'transfer.availableOut', { amount: formatAmount(max, scale), asset: v.asset })}
        />
        {v.direction === 'in' && a !== undefined && <TransferQuotaBlock token={token} asset={v.asset} entering={entering} refresh={quotaRefresh} />}
        {notEnabled && <Notice kind="info">{t('transfer.unavailable')}</Notice>}
        {form.failure !== null && <ErrorNotice error={form.failure} {...(scenario === undefined ? {} : { scenario })} />}
        <Button type="submit" variant="primary" wide loading={form.pending}>{t('transfer.submit')}</Button>
      </form>
      )}
    </Dialog>
  )
}

/** 资产的小数位：以资金账户可划入额的位数为准；各金额先换算到它再比较，不靠「各处刚好同位数」。 */
const scaleOf = (a: TransferAsset): number => a.fundingAvailable.scale

function maxOf(a: TransferAsset, direction: TransferDirection): bigint {
  const d = direction === 'in' ? a.fundingAvailable : a.tradingFree
  if (d === null) return 0n
  const v = truncateScale(d.value, d.scale, scaleOf(a))
  return v < 0n ? 0n : v
}
