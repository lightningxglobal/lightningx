import {useSyncExternalStore} from 'react'
import {connected,onChange,Refused} from '../../api/rust/private'
import {rust} from '../../api/rust/http'
// 下单区：限价单与当前账户可用的保护市价单。
// 价格、数量、金额从输入到提交都是 bigint 定点，不经过 number；本地校验只拦步长与最小量，
// 限价带、名义额上限、可用余额只作警告——是否被拒以服务端为准。
import { useId, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { Link } from 'react-router'
import { lookupOrder } from '../../api/orders'
import { placeOrder } from '../../api/trading'
import { SIDES, TIFS, type OrderStatus, type OrderType, type Side, type SymbolInfo, type TimeInForce } from '../../api/types'
import { PATHS } from '../../app/paths'
import { useConnectionStatus } from '../../app/streams/Streams'
import { usePlatformStatus } from '../../app/streams/Platform'
import { useTradePage } from '../../app/trade/TradePageContext'
import { useCapability } from '../../shared/errors/capability'
import { CODE, codeOf, describeError, hasUnknownWriteOutcome, isScopeDenied, newIdempotencyKey } from '../../shared/errors/errors'
import { formatBasisPoints, formatFixed, parseDecimalInput } from '../../shared/format/fixed'
import { useAsyncAction } from '../../shared/hooks/useAsyncAction'
import { usePref } from '../../shared/prefs/prefs'
import { Button, Checkbox, ConfirmDialog, cx, ErrorNotice, NumberInput, Notice, Select, Tooltip, useToast } from '../../shared/ui'
import { OrderQuotaLine } from './OrderQuotaLine'
import { LeverageDialog } from './LeverageDialog'
import { bracketCap, estimateMargin, orderValue, quickQty, reduceOnlyQty, rescale } from './orderMath'
import { useSymbolAccount } from './symbolContext'
import { useTradeData } from './tradeData'
import { validateOrder, type FieldError } from './validate'

const QUICK = [25n, 50n, 75n, 100n] as const

interface Values {
  type: OrderType
  side: Side
  price: string
  qty: string
  tif: TimeInForce
  reduceOnly: boolean
}

const clientOrderIdOf = (key: string) => rust ? 'web-'+key.replaceAll('-','').slice(0,28) : `web-${key}`

/** 一次提交的完整内容（含 client_order_id）。失败后重试只原样重发这一份，不读当前表单。 */
type OrderScope = { token: string | null; symbol: string }

interface Submission {
  marginMode: 'cross' | 'isolated'
  clientOrderId: string
  scope: OrderScope
  type: OrderType
  side: Side
  tif: TimeInForce
  price: bigint | null
  qty: bigint
  reduceOnly: boolean
}

export function OrderForm({ sym }: { sym: SymbolInfo }) {
  const { t } = useTranslation('trade')
  const { t: tc } = useTranslation()
  const toast = useToast()
  const data = useTradeData()
  const { picked, sideIntent } = useTradePage()
  const [marginMode, setMarginMode] = useState<'cross' | 'isolated'>('cross')
  const acct = useSymbolAccount(sym, rust ? marginMode : undefined)
  const platform = usePlatformStatus()
  const conn = useConnectionStatus()
  const confirmPref = usePref('confirmOrder')
  const marketCapability = data.token !== null && data.riskParams.state.kind === 'ready' ? acct.risk?.marketOrder : undefined
  const marketRules = marketCapability?.qtyStep.scale === sym.qtyScale ? marketCapability : undefined
  const marketAvailable = marketRules !== undefined || (rust && data.token !== null)

  const closeOnly = sym.tradingState === 'CLOSE_ONLY'
  const [values, setValues] = useState<Values>({ type: 'ORDER_TYPE_LIMIT', side: 'SIDE_BUY', price: picked.price, qty: '', tif: 'TIME_IN_FORCE_GTC', reduceOnly: false })
  const [submitted, setSubmitted] = useState(false)
  const [orderStatus, setOrderStatus] = useState<OrderStatus | null>(null)
  const [failure, setFailure] = useState<unknown>(null)
  // 失败的那一份提交（重试用）与等待确认的那一份
  const [failed, setFailed] = useState<Submission | null>(null)
  const [toConfirm, setToConfirm] = useState<Submission | null>(null)
  const [leverageOpen, setLeverageOpen] = useState(false)
  const key = useRef<string | null>(null)
  const draftVersion = useRef(0)
  const [draftScope, setDraftScope] = useState({ token: data.token, symbol: sym.symbol, marketAvailable })
  const activeScope = useRef<OrderScope>({ token: data.token, symbol: sym.symbol })
  const scopeChanged = draftScope.token !== data.token || draftScope.symbol !== sym.symbol
  let synced = values
  if (scopeChanged || draftScope.marketAvailable !== marketAvailable) {
    setDraftScope({ token: data.token, symbol: sym.symbol, marketAvailable })
    if (values.type === 'ORDER_TYPE_MARKET' && (scopeChanged || !marketAvailable)) {
      synced = { ...synced, qty: '' }
      setSubmitted(false)
      key.current = null
    }
    if (!marketAvailable && toConfirm?.type === 'ORDER_TYPE_MARKET') setToConfirm(null)
    if (scopeChanged) {
      activeScope.current = { token: data.token, symbol: sym.symbol }
      draftVersion.current++
      setFailure(null)
      setFailed(null)
      setToConfirm(null)
      setOrderStatus(null)
      key.current = null
    }
  }

  // 点盘口带价、手机底部买卖按钮、「平仓」填单：在渲染期同步，避免 effect 里再 setState
  const [seen, setSeen] = useState({ price: picked.seq, side: sideIntent?.seq ?? 0, intent: data.intent?.seq ?? 0 })
  if (picked.seq !== seen.price || (sideIntent?.seq ?? 0) !== seen.side || (data.intent?.seq ?? 0) !== seen.intent) {
    if (picked.seq !== seen.price) synced = { ...synced, price: picked.price }
    if (sideIntent !== null && sideIntent.seq !== seen.side) synced = { ...synced, side: sideIntent.side }
    // 只接受本合约的填单（平仓要先取盘口，期间用户可能已经切了合约）
    if (data.intent !== null && data.intent.seq !== seen.intent && data.intent.symbol === sym.symbol) {
      synced = { ...synced, type: 'ORDER_TYPE_LIMIT', side: data.intent.side, price: data.intent.price, qty: data.intent.qty, reduceOnly: data.intent.reduceOnly }
    }
    setSeen({ price: picked.seq, side: sideIntent?.seq ?? 0, intent: data.intent?.seq ?? 0 })
    draftVersion.current++
    key.current = null
    // 内容被点价、买卖按钮、平仓填单改了：上一次失败的那份提交不再是眼前这张单
    setFailure(null)
    setFailed(null)
    setOrderStatus(null)
  }
  if (synced !== values) setValues(synced)

  const set = (patch: Partial<Values>) => {
    draftVersion.current++
    setValues({ ...values, ...patch })
    setFailure(null)
    setFailed(null)
    setOrderStatus(null)
    key.current = null // 内容变了：换新的幂等键
  }

  const isMarket = values.type === 'ORDER_TYPE_MARKET'
  const marketBlocked = isMarket && !marketAvailable
  const quantityRules = isMarket ? marketRules : undefined
  const minQty = quantityRules?.minQty.value ?? sym.minQty
  const qtyStep = quantityRules?.qtyStep.value ?? sym.stepSize
  const result = validateOrder(values, sym, quantityRules, rust)
  const errors = result.ok ? {} : result.errors
  const say = (e: FieldError | undefined, raw: string) => (e === undefined || (raw.trim() === '' && !submitted) ? undefined : t(e.key, e))

  // ---- 能不能下 ----
  // 合同：表外取值按不可交易处理（market-data.md）；只许平仓单独处理
  const halted = sym.tradingState !== 'TRADING' && !closeOnly
  const paused = platform === 'PAUSED'
  const stale = conn === 'reconnecting'
  const online=useSyncExternalStore(onChange,connected)
  const blocked = halted || paused || stale || (rust && !online)
  const buy = values.side === 'SIDE_BUY'
  const reduceOnly = values.reduceOnly || closeOnly

  // ---- 估算（只在数据读口有时显示，不造假）----
  const scalePrice = sym.priceScale
  const spec = result.ok ? result.spec : null
  const value = spec?.price == null ? null : orderValue(spec.price, spec.qty, sym.qtyScale)
  const margin = value !== null && acct.leverage !== null && !reduceOnly ? estimateMargin(value, acct.leverage) : null
  const free = acct.riskRow?.free ?? (rust ? data.balance.data?.assets.find(a=>a.asset===acct.asset)?.trading.available : null) ?? null
  const warnings: string[] = []
  if (value !== null) {
    const cap = acct.risk?.maxOrderNotional ?? null
    if (cap !== null && value > rescale(cap, scalePrice)) warnings.push(t('warn.notional', { max: acct.money(cap), asset: acct.asset }))
    if (margin !== null && free !== null && margin > rescale(free, scalePrice)) warnings.push(t('warn.free', { need: acct.money({ value: margin, scale: scalePrice }), free: acct.money(free), asset: acct.asset }))
  }
  const openCount = data.openOrders.data?.length ?? 0
  // 合约级与账户级两个挂单数上限，取较小的比；本合约的挂单数只是账户总数的下限，所以账户级的只在已经达到时才有把握
  const limits = [acct.risk?.maxOpenOrders ?? null, data.riskParams.data?.accountLimits?.maxOpenOrders ?? null].filter((n): n is number => n !== null)
  const limitOrders = limits.length === 0 ? null : Math.min(...limits)
  if (limitOrders !== null && openCount >= limitOrders) warnings.push(t('warn.openOrders', { max: String(limitOrders) }))

  // ---- 25/50/75/100% 快捷档 ----
  const parsed = parseDecimalInput(values.price, sym.priceScale)
  const parsedPrice = errors.price === undefined && parsed.ok ? parsed.value : null
  let quickReason: string | null = null
  if (isMarket) quickReason = t('quick.marketUnavailable')
  else if (parsedPrice === null) quickReason = t('quick.noPrice')
  else if (reduceOnly) {
    const net = acct.position?.net ?? null
    if (net === null || net.value === 0n) quickReason = t('quick.noPosition')
    else if ((buy && net.value > 0n) || (!buy && net.value < 0n)) quickReason = t('quick.wrongSide')
  } else if (free === null) quickReason = t('quick.noBalance')
  else if (acct.riskRow?.riskState === 'unknown') quickReason = t('quick.riskUnknown')
  else if (acct.leverage === null) quickReason = t('quick.noLeverage')

  const applyQuick = (pct: bigint) => {
    const price = parsedPrice ?? 0n
    let qty = 0n
    if (reduceOnly) {
      if (acct.position !== null) qty = reduceOnlyQty(acct.position.net, pct, sym.qtyScale, sym.stepSize)
    } else if (free !== null && acct.leverage !== null) {
      qty = quickQty({
        free, leverage: acct.leverage, pct, price, priceScale: scalePrice, qtyScale: sym.qtyScale, step: sym.stepSize,
        maxQty: sym.maxQtyLimit ?? null,
        maxOrderNotional: acct.risk?.maxOrderNotional ?? null,
        leverageCap: acct.risk === null ? null : bracketCap(acct.risk.brackets, acct.leverage),
      })
    }
    set({ qty: qty > 0n ? formatFixed(qty, sym.qtyScale) : '' })
    if (qty === 0n) toast({ kind: 'info', title: t('quick.tooSmall') })
  }

  // ---- 提交 ----
  const baseCode = acct.base
  const summaryOf = ({ side, qty, price }: Pick<Submission, 'side' | 'qty' | 'price'>) => {
    const fields = { side: t(`side.${side}`), qty: formatFixed(qty, sym.qtyScale), base: baseCode }
    return price === null
      ? t('form.marketSummary', fields)
      : t('form.summary', { ...fields, price: formatFixed(price, sym.priceScale), quote: acct.quote })
  }
  const sameScope = (sub: Submission) => sub.scope === activeScope.current
  const canSend = (sub: Submission) => !blocked && sameScope(sub) &&
    (!rust || (sub.marginMode === marginMode && (!closeOnly || sub.reduceOnly))) && (sub.type !== 'ORDER_TYPE_MARKET' || marketAvailable)
  const needsOrderCheck = failed !== null && sameScope(failed) && (codeOf(failure) === CODE.outcomeUnconfirmed || hasUnknownWriteOutcome(failure))
  const [checkOrder, checkingOrder] = useAsyncAction(async (sub: Submission) => {
    const { token, symbol } = sub.scope
    if (token === null || !sameScope(sub)) return
    const version = draftVersion.current
    let order
    try {
      order = await lookupOrder(token, sub.clientOrderId)
    } catch {
      return // The original submission still needs confirmation.
    }
    if (order.clientOrderId !== sub.clientOrderId || order.symbol !== symbol || !sameScope(sub) || draftVersion.current !== version) return
    if (key.current !== null && clientOrderIdOf(key.current) === sub.clientOrderId) {
      key.current = null
      setValues((v) => ({ ...v, qty: '' }))
      setSubmitted(false)
    }
    setFailed(null)
    setFailure(null)
    setOrderStatus(order.status)
  })
  const [send, pending] = useAsyncAction(async (sub: Submission) => {
    const { token, symbol } = sub.scope
    if (token === null || !canSend(sub)) return
    try {
      const r = await placeOrder(token, {
        ...(rust ? { marginMode: sub.marginMode } : {}),
        clientOrderId: sub.clientOrderId, symbol, side: sub.side, type: sub.type, tif: sub.tif,
        price: sub.price, qty: sub.qty, reduceOnly: sub.reduceOnly, priceScale: sym.priceScale, qtyScale: sym.qtyScale,
      })
      if (!sameScope(sub)) return
      toast({ kind: 'success', title: t('feedback.accepted'), description: t('feedback.acceptedDetail', { id: r.exchOrderId.toString() }) })
      key.current = null
      setValues((v) => ({ ...v, qty: '' }))
      setSubmitted(false)
      setFailure(null)
      setFailed(null)
      setToConfirm(null)
    } catch (e) {
      if (!sameScope(sub)) return
      if(e instanceof Refused){
        toast({kind:'reject',title:t('feedback.rejected'),description:e.message})
        key.current=null
        setFailure(null)
        setFailed(null)
        setToConfirm(null)
        return
      }
      if (codeOf(e) === 3001) {
        toast({ kind: 'reject', title: t('feedback.rejected'), description: describeError(e).message })
        data.reportRejection(sub.clientOrderId)
      }
      setFailure(e)
      setFailed(sub)
      setToConfirm(null)
    } finally {
      // 被拒的单服务端也会记一行，所以成败都重拉；下单额度也用掉了一笔（被拒于限流的那次不计，读一下就知道）
      if (sameScope(sub)) {
        data.openOrders.reload()
        data.orderQuota.reload()
      }
    }
  })
  // 首次提交与重试走同一条路：不能下的时候不发，要确认的时候先确认
  const go = (sub: Submission) => {
    if (!canSend(sub) || pending || needsOrderCheck) return
    if (confirmPref !== false || sub.reduceOnly) setToConfirm(sub)
    else void send(sub)
  }

  const onSubmit = (e: { preventDefault: () => void }) => {
    e.preventDefault()
    setSubmitted(true)
    if (!result.ok || needsOrderCheck) return
    setOrderStatus(null)
    key.current ??= newIdempotencyKey()
    go({ clientOrderId: clientOrderIdOf(key.current), scope: activeScope.current, ...result.spec, marginMode, reduceOnly })
  }

  const sideWord = t(`side.${values.side}`)
  const summary = spec === null ? null : summaryOf(spec)
  // 杠杆控件始终显示（7.4：不隐藏，让用户知道有这个功能）；读口不在、或这个部署没有杠杆设置命令时禁用并说明
  const whyOffId = useId()
  const userCommand = useCapability('user-command')
  const leverageOn = !rust && acct.leverage !== null && userCommand !== 'unavailable'
  const modeLabel = acct.position?.mode === 'isolated' ? t('mode.isolated') : t('mode.cross')

  return (
    <section className="trade-form-panel" aria-label={t('form.title')} data-testid="order-form">
      <header className="trade-form-head">
        <h2>{t('form.title')}</h2>
        {!marketAvailable && !isMarket && <span className="trade-form-kind">{t('form.limitOnly')}</span>}
        <Tooltip content={leverageOn ? t('leverage.open') : t('leverage.unavailable')}>
          <button
            type="button"
            className={cx('trade-chip', !leverageOn && 'trade-chip-off')}
            aria-disabled={!leverageOn}
            // 启用时名称以可见文字开头（label-in-name）；禁用时名称就是可见文字，原因放在 aria-describedby 里
            {...(leverageOn
              ? { 'aria-label': `${modeLabel} ${t('leverage.times', { n: (acct.leverage ?? 0n).toString() })} · ${t('leverage.open')}` }
              : { 'aria-describedby': whyOffId })}
            onClick={() => { if (leverageOn) setLeverageOpen(true) }}
          >
            {leverageOn || (rust && acct.leverage !== null) ? (
              <>
                {!rust && <span>{modeLabel}</span>}
                <span className="num">{t('leverage.times', { n: (acct.leverage ?? 0n).toString() })}</span>
              </>
            ) : (
              <>
                <span>{t('leverage.chip')}</span>
                <span className="num">{tc('state.dash')}</span>
              </>
            )}
          </button>
        </Tooltip>
        {!leverageOn && !rust && <span id={whyOffId} className="sr-only">{t('leverage.unavailable')}</span>}
      </header>
      {rust&&<p id={whyOffId} className="trade-hint">{online?t('orderCapabilities'):t('privateConnecting')}</p>}

      <form className="trade-form-body" onSubmit={onSubmit} noValidate>
        {rust && (
          <div role="group" aria-label={t('leverage.mode')}>
            {(['cross', 'isolated'] as const).map((mode) => (
              <Button key={mode} type="button" size="sm" variant={marginMode === mode ? 'default' : 'ghost'}
                aria-pressed={marginMode === mode} disabled={pending || needsOrderCheck}
                onClick={() => {
                  if (mode === marginMode) return
                  setMarginMode(mode)
                  setToConfirm(null)
                  set({ qty: '' })
                }}>{t(`mode.${mode}`)}</Button>
            ))}
          </div>
        )}
        {(marketAvailable || isMarket) && (
          <div role="group" aria-label={t('form.orderType')}>
            <Button size="sm" variant={isMarket ? 'ghost' : 'default'} aria-pressed={!isMarket}
              onClick={() => { if (isMarket) set({ type: 'ORDER_TYPE_LIMIT' }) }}>{t('form.limit')}</Button>
            {marketAvailable && <Button size="sm" variant={isMarket ? 'default' : 'ghost'} aria-pressed={isMarket}
              onClick={() => { if (!isMarket) set({ type: 'ORDER_TYPE_MARKET' }) }}>{t('form.market')}</Button>}
          </div>
        )}
        <div className="trade-side" role="group" aria-label={t('form.side')}>
          {SIDES.map((s) => (
            <button
              key={s}
              type="button"
              className={s === 'SIDE_BUY' ? 'trade-side-buy' : 'trade-side-sell'}
              aria-pressed={values.side === s}
              onClick={() => set({ side: s })}
            >
              {t(`side.${s}`)}
            </button>
          ))}
        </div>

        {free !== null && (
          <dl className="trade-kv trade-kv-avail">
            <dt>{t('form.available')}</dt>
            <dd className="num">{acct.money(free)} <span className="faint">{acct.asset}</span></dd>
          </dl>
        )}

        {!isMarket && <NumberInput
          label={t('form.price', { quote: acct.quote })}
          value={values.price}
          onChange={(price) => set({ price })}
          scale={sym.priceScale}
          step={sym.tickSize}
          min={sym.tickSize}
          placeholder={formatFixed(sym.tickSize, sym.priceScale)}
          disabled={blocked}
          error={say(errors.price, values.price)}
        />}
        <NumberInput
          label={t('form.qty')}
          value={values.qty}
          onChange={(qty) => set({ qty })}
          scale={sym.qtyScale}
          step={qtyStep}
          min={minQty}
          placeholder={formatFixed(minQty, sym.qtyScale)}
          suffix={baseCode}
          disabled={blocked || marketBlocked}
          error={say(errors.qty, values.qty)}
        />

        <div className="trade-quick" role="group" aria-label={t('quick.label')}>
          {QUICK.map((p) => (
            <button key={p.toString()} type="button" className="trade-quick-btn num" disabled={blocked || quickReason !== null} onClick={() => applyQuick(p)}>
              {p.toString()}%
            </button>
          ))}
        </div>
        {quickReason !== null && !marketBlocked && <p className="trade-hint">{quickReason}</p>}

        <div className="trade-opts">
          {!isMarket && <Select<TimeInForce>
            label={t('form.tif')}
            value={values.tif}
            onChange={(tif) => set({ tif })}
            options={TIFS.map((f) => ({ value: f, label: t(`tifShort.${f}`) }))}
            disabled={blocked}
            size="sm"
          />}
          {rust && isMarket && <p className="trade-hint">{t('marketIoc')}</p>}
          {quantityRules !== undefined && <p className="trade-hint">{t('form.marketProtection', { band: formatBasisPoints(BigInt(quantityRules.protectionBandBps)) })}</p>}
          {marketBlocked && <p className="trade-hint">{t('validate.marketUnavailable')}</p>}
          <Checkbox label={t('form.reduceOnly')} checked={reduceOnly} onChange={(reduceOnlyNext) => set({ reduceOnly: reduceOnlyNext })} disabled={blocked || closeOnly || marketBlocked} />
        </div>

        {!isMarket && <dl className="trade-kv">
          <dt>{t('form.value')}</dt>
          <dd className="num">{value === null ? tc('state.dash') : `≈ ${acct.money({ value, scale: scalePrice })}`} <span className="faint">{acct.quote}</span></dd>
          {margin !== null && (
            <>
              <dt>{t('form.margin')}</dt>
              <dd className="num">≈ {acct.money({ value: margin, scale: scalePrice })} <span className="faint">{acct.asset}</span></dd>
            </>
          )}
        </dl>}
        {margin !== null && <p className="trade-hint">{t('form.marginReferenceNote')}</p>}
        {value !== null && reduceOnly && <p className="trade-hint">{t('form.reduceOnlyReserveNote')}</p>}

        {warnings.length > 0 && (
          <Notice kind="warn" className="trade-warn">
            <ul>{warnings.map((w) => <li key={w}>{w}</li>)}</ul>
          </Notice>
        )}

        {halted && <Notice kind="warn">{t('blocked.halted')}</Notice>}
        {closeOnly && <Notice kind="info">{t('blocked.closeOnly')}</Notice>}
        {paused && <Notice kind="warn">{tc('platform.halted')}</Notice>}
        {stale && <Notice kind="warn">{tc('tradePage.staleDisabled')}</Notice>}

        <Button type="submit" variant={buy ? 'buy' : 'sell'} size="lg" wide loading={pending} disabled={blocked || marketBlocked || needsOrderCheck}>
          {t('form.submit', { side: sideWord, base: baseCode })}
        </Button>
        {summary !== null && <p className="trade-summary num">{summary}</p>}
        <OrderQuotaLine />

        {orderStatus !== null && <p role="status">{t('feedback.orderStatus', { status: t(`status.${orderStatus}`) })}</p>}
        {failure !== null && (
          <div role="alert" className="trade-failure">
            <ErrorNotice
              error={failure}
              {...(isScopeDenied(failure) ? { scenario: t('error.scopeDenied') } : {})}
              {...(failed !== null && canSend(failed) && !needsOrderCheck ? { onRetry: () => go(failed) } : {})}
              retrying={pending}
            />
            {needsOrderCheck && failed !== null && data.token !== null && (
              <>
                <p role="status">{t('feedback.orderPending')}</p>
                <Button type="button" size="sm" variant="ghost" loading={checkingOrder}
                  onClick={() => { void checkOrder(failed) }}>
                  {t('feedback.checkOrder')}
                </Button>
              </>
            )}
            {isScopeDenied(failure) && <Link to={PATHS.verifyEmail} className="trade-link">{t('error.verifyEmail')}</Link>}
          </div>
        )}
      </form>

      <ConfirmDialog
        open={toConfirm !== null && canSend(toConfirm)}
        onOpenChange={(o) => { if (!pending && !o) setToConfirm(null) }}
        title={t('confirm.title')}
        confirmLabel={t('confirm.submit')}
        pending={pending}
        onConfirm={() => { if (toConfirm !== null) void send(toConfirm) }}
      >
        {rust && toConfirm && <p>{t(`mode.${toConfirm.marginMode}`)}</p>}
        <p className="trade-confirm-line num">{toConfirm === null ? null : summaryOf(toConfirm)}</p>
        <p className="faint">{toConfirm?.type === 'ORDER_TYPE_MARKET'
          ? t(toConfirm.reduceOnly ? 'confirm.marketReduceOnly' : 'confirm.market')
          : t(toConfirm?.reduceOnly === true ? 'confirm.reduceOnly' : 'confirm.limit')}</p>
      </ConfirmDialog>

      {leverageOpen && leverageOn && <LeverageDialog sym={sym} acct={acct} token={data.token} onClose={() => setLeverageOpen(false)} onChanged={() => { data.positions.reload(); data.balance.reload() }} />}
    </section>
  )
}
