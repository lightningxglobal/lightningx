import {onChange} from '../../api/rust/private'
import {rust} from '../../api/rust/http'
// 交易包的共享数据：余额、仓位、风险参数、当前委托，加上私有流的事件反馈（轻提示）。
// 下单区、底部页签、风险条是交易页里三个互不嵌套的格子，它们读同一份数据，所以由交易页在格子外面包一层（TradeBoundary）。
// 原则（规划 7.2）：orders／fills 的帧只用来触发重拉，列表以查询为准；account／positions 的帧自带完整视图，直接替换。
import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { useTranslation } from 'react-i18next'
import { accountFrameFromWire, getBalance, getPositions, positionsFrameFromWire, type BalanceView, type PositionsView } from '../../api/accountRead'
import { queryOrders } from '../../api/orders'
import { getOrderQuota, type OrderQuota } from '../../api/quota'
import { getRiskParams, type RiskParams } from '../../api/riskParams'
import type { ErrorEnvelope, OrderView, Side, SymbolInfo, WsFrame } from '../../api/types'
import { useCurrentAccount } from '../../app/account/CurrentAccount'
import { useChannels, usePrivateStream } from '../../app/streams/Streams'
import { useRemote, type Remote } from '../../app/data/useRemote'
import { isLogoutPending } from '../../api/session'
import { copyForCode } from '../../shared/errors/errors'
import { isChannelNotEnabled, useCapability } from '../../shared/errors/capability'
import { formatFixed } from '../../shared/format/fixed'
import { i18n } from '../../shared/i18n'
import { useToast } from '../../shared/ui'

/** 「平仓」等操作要往下单区填的内容。seq 每填一次加一：连点同一个也算一次新的填入。 */
export interface OrderIntent {
  seq: number
  /** 填给哪个合约：下单区只接受本合约的。 */
  symbol: string
  side: Side
  price: string
  qty: string
  reduceOnly: boolean
}

export interface TradeData {
  /** 当前账户的令牌句柄；未登录为 null（此时各项读取都不发）。 */
  token: string | null
  balance: Remote<BalanceView>
  positions: Remote<PositionsView>
  riskParams: Pick<Remote<RiskParams>, 'data' | 'state'>
  /** 下单额度（下单、撤单、全撤共用，按账户等级的 10 秒与 60 秒窗口）。读不到就是读不到，不当成 0 或没有限制。自己的下单、撤单之后重读。 */
  orderQuota: Remote<OrderQuota>
  /** 本合约的未了结委托。 */
  openOrders: Remote<OrderView[]>
  /** orders／fills 有新动静就加一：委托历史、成交这些「打开页签才查」的列表靠它重拉。 */
  activity: number
  latestRejection: { clientOrderId: string; observedAt: number } | null
  reportRejection: (clientOrderId: string) => void
  intent: OrderIntent | null
  fillOrder: (i: Omit<OrderIntent, 'seq'>) => void
}

const TradeDataContext = createContext<TradeData | null>(null)
export { TradeDataContext }

export function useTradeData(): TradeData {
  const v = useContext(TradeDataContext)
  if (v === null) throw new Error('useTradeData must be used inside <TradeDataProvider>')
  return v
}

/** 推送里信封的本站文案；服务端 err_msg 不直接显示。 */
export function envelopeMessage(env: ErrorEnvelope): string {
  return copyForCode(env.errCode) ?? i18n.t('errors:generic')
}

/** 提示里的说明：本站文案加错误码（排查用），服务端原文不放。 */
const envelopeDetail = (env: ErrorEnvelope): string => `${envelopeMessage(env)} (${env.errCode})`

const DEBOUNCE_MS = 150
// 事件持续不断（做市账户每几十毫秒一帧）时，只防抖会一直等不到「安静」，当前委托就停在上次重拉的样子；
// 所以从第一个待处理的帧算起，最迟这么久也要重拉一次
const MAX_WAIT_MS = 1000

/** 私有流上这个部署可能没有的频道（单进程后端没有账户数据，也可能没有平台状态）。 */
const OPTIONAL_CHANNELS = ['account', 'positions', 'platform']

/** 账户视图的新旧（websocket-private.md：切换或灾备恢复后 incarnation 变大、acct_seq 可能从更小值重来；resync 帧不比，无条件整体替换）：先比任期（incarnation）再比 acct_seq；相等算新（标记价刷新帧的 acct_seq 与上一帧相同）。 */
function isNewer(next: { incarnation: bigint; acctSeq: bigint }, prev: { incarnation: bigint; acctSeq: bigint }): boolean {
  return next.incarnation !== prev.incarnation ? next.incarnation > prev.incarnation : next.acctSeq >= prev.acctSeq
}

/** HTTP 快照并进已有数据：请求在途期间推来了更新的帧，晚到的旧快照不覆盖它。 */
const keepNewer = <V extends { incarnation: bigint; acctSeq: bigint }>(prev: V | null, next: V): V => (prev !== null && !isNewer(next, prev) ? prev : next)

/** sym、symbols 由交易页传入：这一层放在「按合约重建」的那一层外面，换合约时订阅与账户数据不重建。 */
export function TradeDataProvider({ sym, symbols, children }: { sym: SymbolInfo; symbols: readonly SymbolInfo[]; children: ReactNode }) {
  const { t } = useTranslation('trade')
  const account = useCurrentAccount()
  const toast = useToast()
  const privateStream = usePrivateStream()
  const token = account?.token ?? null
  const symbol = sym.symbol

  const balance = useRemote(token === null ? null : () => getBalance(token), [token], { capability: 'accounts', merge: keepNewer })
  const positions = useRemote(token === null ? null : () => getPositions(token), [token], { capability: 'accounts', merge: keepNewer })
  const riskParamsScope = useMemo(() => ({ token, symbol }), [token, symbol])
  const riskParamsQuery = useRemote(
    token === null ? null : async () => ({ scope: riskParamsScope, params: await getRiskParams(token, symbol) }),
    [riskParamsScope],
    { capability: 'risk-params' },
  )
  // useRemote clears old data after render. Bind the snapshot to this query before exposing it.
  const riskParams = {
    data: riskParamsQuery.data?.scope === riskParamsScope ? riskParamsQuery.data.params : null,
    state: riskParamsQuery.state,
  }
  const orderQuota = useRemote(token === null ? null : () => getOrderQuota(token), [token], { capability: 'order-quota' })
  const openOrders = useRemote(token === null ? null : () => queryOrders(token, { status: 'open', symbol }), [token, symbol])
  const [activity, setActivity] = useState(0)
  const [rejection, setRejection] = useState<(NonNullable<TradeData['latestRejection']> & { token: string; symbol: string }) | null>(null)
  const latestRejection = rejection?.token === token && rejection.symbol === symbol ? rejection : null
  const rejectionScope = useRef({ token, symbol })
  rejectionScope.current = { token, symbol }
  const reportRejection = useCallback((clientOrderId: string) => {
    const current = rejectionScope.current
    if (token === null || current.token !== token || current.symbol !== symbol) return
    setRejection({ token, symbol, clientOrderId, observedAt: Date.now() })
  }, [token, symbol])
  const [intent, setIntent] = useState<OrderIntent | null>(null)

  const reloadOrders = openOrders.reload
  const reloadBalance = balance.reload
  const reloadPositions = positions.reload
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null)
  const firstPending = useRef<number | null>(null) // 本轮第一个待处理帧的到达时刻
  useEffect(() => () => {
    if (timer.current !== null) clearTimeout(timer.current)
    firstPending.current = null
  }, [])
  // 短时间内多帧到达合并成一次重拉；帧不停地来时，从第一帧起最迟 MAX_WAIT_MS 也重拉
  const touch = useCallback(() => {
    if (timer.current !== null) clearTimeout(timer.current)
    const now = Date.now()
    firstPending.current ??= now
    const wait = Math.max(0, Math.min(DEBOUNCE_MS, firstPending.current + MAX_WAIT_MS - now))
    timer.current = setTimeout(() => {
      timer.current = null
      firstPending.current = null
      // 退出已开始：令牌随时被服务端作废，这时再取只会得 401
      if (isLogoutPending()) return
      reloadOrders()
      if(rust){reloadBalance();reloadPositions()}
      setActivity((n) => n + 1)
    }, wait)
  }, [reloadOrders,reloadBalance,reloadPositions])

  useEffect(()=>{
    if(!rust||!token)return
    return onChange(touch)
  },[token,touch])
  const onOrderFrame = (f: WsFrame) => {
    if (f.kind === 'error') {
      // 这个部署没有的可选频道（订阅得 1004）是「能力不在」，不是错误；别的错误是真错误，显示本站文案加错误码与频道
      if (OPTIONAL_CHANNELS.some((c) => isChannelNotEnabled(f, c))) return
      toast({ kind: 'error', title: t('feedback.streamError'), description: `${envelopeMessage(f.envelope)} (${f.envelope.errCode}${f.channel === null ? '' : ` · ${f.channel}`})` })
      return
    }
    if (f.kind === 'resyncRequired') {
      if (timer.current !== null) {
        clearTimeout(timer.current)
        timer.current = null
      }
      firstPending.current = null
      if (!isLogoutPending()) {
        reloadOrders()
        setActivity((n) => n + 1)
      }
    } else if (f.kind === 'order') {
      const b = f.event.body
      if (b.case === 'orderRejected') toast({ kind: 'reject', title: t('feedback.rejected'), description: envelopeDetail(b.value.error) })
      else if (b.case === 'cancelRejected') toast({ kind: 'reject', title: t('feedback.cancelRejected'), description: envelopeDetail(b.value.error) })
      else if (b.case === 'orderUpdated' && b.value.error !== null) toast({ kind: 'error', title: t('feedback.orderError'), description: envelopeDetail(b.value.error) })
      touch()
    } else if (f.kind === 'fill') {
      const s = symbols.find((x) => x.symbol === f.fill.symbol) ?? sym
      toast({
        kind: 'fill',
        title: t('feedback.filled'),
        description: t('feedback.filledDetail', { side: t(`side.${f.fill.side}`), qty: formatFixed(f.fill.qty, s.qtyScale), price: formatFixed(f.fill.price, s.priceScale), symbol: f.fill.symbol }),
      })
      touch()
    } else if (f.kind === 'sendFailed') {
      toast({ kind: 'error', title: t('feedback.sendFailed'), description: envelopeDetail(f.envelope) })
      touch()
    }
  }
  useChannels(privateStream, token === null ? [] : ['orders', 'fills'], {
    onFrame: onOrderFrame,
    // 2015：令牌有效但账户没有读取权限，刷新和重新登录都没用；私有连接已停，提示即可
    onScopeDenied: () => toast({ kind: 'error', title: t('feedback.scopeDenied'), description: i18n.t('live.scopeDenied') }),
    // 解不开的帧：以查询为准，重拉；提示里不放解码错误的原文
    onBadFrame: () => { toast({ kind: 'error', title: t('feedback.badFrame') }); touch() },
    // 重连后断线期间漏掉的帧靠重拉补上
    onOpen: ({ reconnect }) => {
      if (!reconnect || isLogoutPending()) return
      reloadOrders()
      riskParamsQuery.reload()
      reloadBalance()
      reloadPositions()
      setActivity((n) => n + 1)
    },
  })

  // 余额与仓位的频道只在这个部署有账户读口时才订（先由上面的 HTTP 读取判定），免得订一个不存在的频道
  const accounts = useCapability('accounts') === 'available'
  useChannels(privateStream, token !== null && accounts ? ['account', 'positions'] : [], {
    onRaw: (raw) => {
      try {
        const a = accountFrameFromWire(raw)
        if (a !== null) {
          balance.setData((prev) => {
            if (a.kind !== 'resync' && prev !== null && !isNewer(a.view, prev)) return prev // 更旧的帧丢掉，相等的是标记价刷新，要收
            // 估值出错时帧不带 risk／assets：沿用上一份，不显示成空
            return { ...a.view, risk: a.view.risk ?? prev?.risk ?? [], assets: a.view.assets ?? prev?.assets ?? [] }
          })
          return
        }
        const p = positionsFrameFromWire(raw)
        if (p !== null) positions.setData((prev) => (p.kind === 'resync' ? p.view : keepNewer(prev, p.view)))
      } catch {
        // 解不开的帧：以查询为准，重拉一次
        reloadBalance()
        reloadPositions()
      }
    },
    onOpen: ({ reconnect }) => {
      if (!reconnect) return
      reloadBalance()
      reloadPositions()
    },
  })

  const fillOrder = useCallback((i: Omit<OrderIntent, 'seq'>) => setIntent((p) => ({ ...i, seq: (p?.seq ?? 0) + 1 })), [])

  const value = useMemo<TradeData>(
    () => ({ token, balance, positions, riskParams, orderQuota, openOrders, activity, latestRejection, reportRejection, intent, fillOrder }),
    [token, balance, positions, riskParams, orderQuota, openOrders, activity, latestRejection, reportRejection, intent, fillOrder],
  )
  return <TradeDataContext.Provider value={value}>{children}</TradeDataContext.Provider>
}
