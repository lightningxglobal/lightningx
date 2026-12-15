// 逐仓保证金的追加与取回（规划 5.2，能力 user-command；契约 openapi 的 adjustIsolatedMargin）。
// amount 是保证金的增量：追加是正数，取回是负数（线上字符串带「-」）；非零、位数不超过结算资产精度，不经过 number。
// 幂等键按「意图」放在模块级（shared/hooks/intentKey.ts），不放在弹窗里：结果不确定（9001、9003、没拿到信封）之后关窗再开、
// 再填同样的内容，仍用同一把键（不会执行两次）；内容改了就是另一个意图、新键；成功或有了明确答复（被拒）就落定，之后是新的一次。
// 服务端的 err_msg 不显示，按错误码给本站文案；是否被拒（保证金够不够维持仓位）以服务端为准，页面只拦明显不对的输入。
import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import type { Position } from '../../api/accountRead'
import { adjustIsolatedMargin } from '../../api/trading'
import type { SymbolInfo } from '../../api/types'
import { isNotEnabled, markCapability } from '../../shared/errors/capability'
import { codeOf } from '../../shared/errors/errors'
import { formatFixed, parseDecimalInput } from '../../shared/format/fixed'
import { formatAmount, truncateScale } from '../../shared/format/number'
import { useAsyncAction } from '../../shared/hooks/useAsyncAction'
import { intentKey, isUncertain, settleIntent } from '../../shared/hooks/intentKey'
import { Button, Dialog, ErrorNotice, Notice, Tabs, TextInput, useToast } from '../../shared/ui'
import type { SymbolAccountView } from './symbolContext'

type Direction = 'add' | 'remove'

export function IsolatedMarginDialog({ sym, position, acct, liquidating, token, onClose, onChanged }: {
  sym: SymbolInfo
  position: Position
  acct: SymbolAccountView
  /** 账户正在被强平处置：只接受追加（6007）。 */
  liquidating: boolean
  token: string | null
  onClose: () => void
  onChanged: () => void
}) {
  const { t } = useTranslation('trade')
  const toast = useToast()
  const scale = position.isolatedMargin.scale
  const [direction, setDirection] = useState<Direction>('add')
  const [amount, setAmount] = useState('')
  const [failure, setFailure] = useState<unknown>(null)
  const [disabled, setDisabled] = useState(false)

  const current = position.isolatedMargin.value
  const parsed = parseDecimalInput(amount, scale)
  const free = acct.riskRow === null ? null : truncateScale(acct.riskRow.free.value, acct.riskRow.free.scale, scale)
  let error: string | undefined
  if (amount !== '') {
    if (!parsed.ok) error = parsed.error === 'TOO_MANY_DECIMALS' ? t('isolated.error.scale', { scale: String(scale) }) : t('isolated.error.format')
    else if (parsed.value === 0n) error = t('isolated.error.zero')
    else if (direction === 'remove' && parsed.value > current) error = t('isolated.error.overRemove')
  }
  const valid = parsed.ok && parsed.value > 0n && error === undefined
  const delta = valid ? (direction === 'add' ? parsed.value : -parsed.value) : null
  const after = delta === null ? null : current + delta
  const addsTooMuch = valid && direction === 'add' && free !== null && parsed.ok && parsed.value > free

  const [apply, pending] = useAsyncAction(async () => {
    if (token === null || !valid || !parsed.ok) return
    setFailure(null)
    let intent = ''
    try {
      const wire = formatFixed(parsed.value, scale)
      const signed = direction === 'add' ? wire : `-${wire}`
      // 意图＝账户（令牌句柄）＋合约＋带符号的金额：内容的任何变化都是另一个意图
      intent = `isolated-margin|${token}|${sym.symbol}|${signed}`
      const r = await adjustIsolatedMargin(token, sym.symbol, signed, intentKey(intent))
      // duplicate：同一把键的重放，上一次已经生效——不能说成「刚刚应用了」
      toast(r.duplicate ? { kind: 'info', title: t('isolated.duplicate') } : { kind: 'success', title: t('isolated.applied') })
      settleIntent(intent)
      onChanged()
      onClose()
    } catch (e) {
      if (isNotEnabled(e)) {
        markCapability('user-command', 'unavailable')
        setDisabled(true)
      } else {
        setFailure(e)
      }
      if (intent !== '' && !isUncertain(e)) settleIntent(intent) // 有了明确答复：下一次是新的一次，换新键
    }
  })

  const change = (patch: { direction?: Direction; amount?: string }) => {
    if (patch.direction !== undefined) setDirection(patch.direction)
    if (patch.amount !== undefined) setAmount(patch.amount)
    setFailure(null) // 内容变了：意图不同，下次提交自然是另一把键
  }

  const scenario = (() => {
    const c = codeOf(failure)
    if (c === 3001) return t(direction === 'add' ? 'isolated.error.insufficientAdd' : 'isolated.error.insufficientRemove')
    if (c === 1001) return t('isolated.error.badRequest')
    return undefined
  })()
  const uncertain = failure !== null && isUncertain(failure)

  return (
    <Dialog
      open
      onOpenChange={(o) => { if (!o && !pending) onClose() }}
      title={t('isolated.title', { symbol: sym.symbol })}
      locked={pending}
      footer={(
        <>
          <Button onClick={onClose} disabled={pending}>{t('isolated.cancel')}</Button>
          <Button variant="primary" loading={pending} disabled={!valid || disabled || (direction === 'remove' && liquidating)} onClick={() => void apply()}>{t('isolated.apply')}</Button>
        </>
      )}
    >
      <div className="trade-lev">
        <Tabs<Direction>
          variant="segment"
          label={t('isolated.direction')}
          value={direction}
          onChange={(d) => change({ direction: d })}
          items={[{ value: 'add', label: t('isolated.add') }, { value: 'remove', label: t('isolated.remove'), disabled: liquidating }]}
        />
        {liquidating && <Notice kind="warn">{t('isolated.liquidating')}</Notice>}
        <TextInput
          label={t('isolated.amount', { asset: acct.asset })}
          numeric
          inputMode="decimal"
          autoComplete="off"
          value={amount}
          onChange={(e) => change({ amount: e.target.value })}
          error={error}
          hint={t('isolated.current', { amount: formatAmount(current, scale), asset: acct.asset })}
        />
        {free !== null && direction === 'add' && <p className="trade-hint">{t('isolated.available', { amount: formatAmount(free, scale), asset: acct.asset })}</p>}
        {after !== null && <p className="trade-hint num">{t('isolated.after', { amount: formatAmount(after, scale), asset: acct.asset })}</p>}
        {addsTooMuch && <Notice kind="warn">{t('isolated.warnAdd')}</Notice>}
        {disabled && <Notice kind="info">{t('isolated.notEnabled')}</Notice>}
        {failure !== null && <ErrorNotice error={failure} {...(scenario === undefined ? {} : { scenario })} />}
        {uncertain && <Notice kind="info">{t('isolated.uncertain')}</Notice>}
      </div>
    </Dialog>
  )
}
