// 杠杆与保证金模式（规划 5.2，能力 user-command）：弹窗显示所选杠杆下的最大可开名义额（由风险参数的档位算），
// 被服务端拒绝时按错误码显示本站文案。有未了结的持仓或委托时服务端会拒（6004），不在前端猜。
import { useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { setLeverage, setMarginMode } from '../../api/trading'
import type { SymbolInfo } from '../../api/types'
import { isNotEnabled, markCapability } from '../../shared/errors/capability'
import { newIdempotencyKey } from '../../shared/errors/errors'
import { useAsyncAction } from '../../shared/hooks/useAsyncAction'
import { Button, Dialog, ErrorNotice, Notice, Tabs, TextInput, useToast } from '../../shared/ui'
import { bracketCap } from './orderMath'
import type { SymbolAccountView } from './symbolContext'

type Mode = 'cross' | 'isolated'

/** 常用档位：服务端不提供步长清单，客户端自备，以合约的最高杠杆为上限（account.md、risk-params）。 */
export const LEVERAGE_PRESETS = ['1', '2', '3', '5', '10', '20'] as const

export function LeverageDialog({ sym, acct, token, onClose, onChanged }: { sym: SymbolInfo; acct: SymbolAccountView; token: string | null; onClose: () => void; onChanged: () => void }) {
  const { t } = useTranslation('trade')
  const toast = useToast()
  const currentMode: Mode = acct.position?.mode === 'isolated' ? 'isolated' : 'cross'
  const [mode, setMode] = useState<Mode>(currentMode)
  const [lev, setLev] = useState(acct.leverage?.toString() ?? '')
  const [failure, setFailure] = useState<unknown>(null)
  const [disabled, setDisabled] = useState(false)
  /** 半成功：模式已经改了而杠杆被拒时，记下改成了什么，界面说清楚。 */
  const [modeChanged, setModeChanged] = useState<Mode | null>(null)
  const keys = useRef<{ mode: string; leverage: string }>({ mode: newIdempotencyKey(), leverage: newIdempotencyKey() })

  const maxLeverage = acct.risk?.maxLeverage ?? null
  const valid = /^[1-9][0-9]{0,4}$/.test(lev) && (maxLeverage === null || BigInt(lev) <= BigInt(maxLeverage))
  const cap = valid && acct.risk !== null ? bracketCap(acct.risk.brackets, BigInt(lev)) : null
  const error = lev !== '' && !valid ? t('leverage.invalid', { max: maxLeverage === null ? '' : String(maxLeverage) }) : undefined

  const pick = (v: string) => { setLev(v); setFailure(null); keys.current.leverage = newIdempotencyKey() }
  // 强平价的方向提示：只有真有持仓才有意义，不报具体价格（强平价以服务端为准，页面自己算容易不一致）
  const liqHint = acct.holding && valid && acct.leverage !== null && BigInt(lev) !== acct.leverage
    ? BigInt(lev) > acct.leverage ? t('leverage.liqCloser') : t('leverage.liqFarther')
    : null

  const [apply, pending] = useAsyncAction(async () => {
    if (token === null || !valid) return
    setFailure(null)
    setModeChanged(null)
    let modeDone = false
    try {
      if (mode !== currentMode) {
        await setMarginMode(token, sym.symbol, mode, keys.current.mode)
        modeDone = true
        setModeChanged(mode)
      }
      if (acct.leverage === null || BigInt(lev) !== acct.leverage) await setLeverage(token, sym.symbol, lev, keys.current.leverage)
      toast({ kind: 'success', title: t('leverage.applied') })
      onChanged()
      onClose()
    } catch (e) {
      // 模式已经生效而杠杆被拒：界面以服务端为准，立刻重读，不留一个半新半旧的显示
      if (modeDone) onChanged()
      if (isNotEnabled(e)) {
        markCapability('user-command', 'unavailable')
        setDisabled(true)
      } else {
        setFailure(e)
      }
    }
  })

  return (
    <Dialog
      open
      onOpenChange={(o) => { if (!o && !pending) onClose() }}
      title={t('leverage.title', { symbol: sym.symbol })}
      locked={pending}
      footer={(
        <>
          <Button onClick={onClose} disabled={pending}>{t('leverage.cancel')}</Button>
          <Button variant="primary" loading={pending} disabled={!valid || disabled} onClick={() => void apply()}>{t('leverage.apply')}</Button>
        </>
      )}
    >
      <div className="trade-lev">
        <Tabs<Mode>
          variant="segment"
          label={t('leverage.mode')}
          value={mode}
          onChange={(m) => { setMode(m); setFailure(null); keys.current.mode = newIdempotencyKey() }}
          items={[{ value: 'cross', label: t('mode.cross') }, { value: 'isolated', label: t('mode.isolated') }]}
        />
        <TextInput
          label={t('leverage.label')}
          numeric
          inputMode="numeric"
          value={lev}
          onChange={(e) => pick(e.target.value)}
          suffix={t('leverage.times', { n: '' })}
          error={error}
          hint={maxLeverage === null ? undefined : t('leverage.max', { max: String(maxLeverage) })}
        />
        <div className="trade-presets" role="group" aria-label={t('leverage.presets')}>
          {LEVERAGE_PRESETS.filter((p) => maxLeverage === null || BigInt(p) <= BigInt(maxLeverage)).map((p) => (
            <button key={p} type="button" className="trade-preset num" aria-pressed={lev === p} onClick={() => pick(p)}>{t('leverage.times', { n: p })}</button>
          ))}
        </div>
        {maxLeverage !== null && (
          <input
            className="trade-slider"
            type="range"
            min="1"
            max={String(maxLeverage)}
            step="1"
            value={valid ? lev : '1'}
            aria-label={t('leverage.slider')}
            onChange={(e) => pick(e.target.value)}
          />
        )}
        {cap !== null && <p className="trade-hint">{t('leverage.cap', { cap: acct.money(cap), asset: acct.asset })}</p>}
        {liqHint !== null && <p className="trade-hint">{liqHint}</p>}
        {disabled && <Notice kind="info">{t('leverage.notEnabled')}</Notice>}
        {failure !== null && modeChanged !== null && <Notice kind="warn">{t('leverage.partial', { mode: t(`mode.${modeChanged}`) })}</Notice>}
        {failure !== null && <ErrorNotice error={failure} />}
      </div>
    </Dialog>
  )
}
