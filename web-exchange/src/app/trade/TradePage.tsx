import { rust } from '../../api/rust/http'
import { Activity, Funds, Ticket } from '../rust/Panels'
// /trade/:symbol。基座写好格子与交易页上下文；格子里的内容来自 features/market/slots 与 features/trade/slots。
import { useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { Link, Navigate, useParams } from 'react-router'
import * as api from '../../api'
import type { SymbolInfo } from '../../api/types'
import { BookSlot, ChartSlot, TickerSlot } from '../../features/market/slots'
import { useTradeData } from '../../features/trade/tradeData'
import { BottomSlot, OrderFormSlot, RiskSlot, TradeBoundary } from '../../features/trade/slots'
import { formatFixed } from '../../shared/format/fixed'
import { usePageTitle } from '../../shared/hooks/usePageTitle'
import { getPref, setPref } from '../../shared/prefs/prefs'
import { describeError } from '../../shared/errors/errors'
import { Button, ErrorDetail, Notice } from '../../shared/ui'
import { useCurrentAccount } from '../account/CurrentAccount'
import { PATHS, tradePath } from '../paths'
import { SessionPending } from '../session/guards'
import { useSession } from '../session/SessionProvider'
import { useLive } from '../streams/useLive'
import { LegacyLiveContext } from './LegacyLive'
import { TradeLayout } from './TradeLayout'
import { TradePageProvider } from './TradePageContext'

type SymbolsState = { kind: 'loading' } | { kind: 'error'; error: unknown } | { kind: 'ok'; symbols: SymbolInfo[] }

function useSymbols(): [SymbolsState, () => void] {
  const [state, setState] = useState<SymbolsState>({ kind: 'loading' })
  const [nonce, setNonce] = useState(0)
  useEffect(() => {
    let alive = true
    setState({ kind: 'loading' })
    api
      .listSymbols()
      .then((symbols) => alive && setState({ kind: 'ok', symbols }))
      .catch((e: unknown) => alive && setState({ kind: 'error', error: e }))
    return () => {
      alive = false
    }
  }, [nonce])
  return [state, () => setNonce(nonce + 1)]
}

/** 合约表还没到手时的三种整块状态；到手了返回 null。 */
function SymbolsGate({ state, reload }: { state: SymbolsState; reload: () => void }) {
  const { t } = useTranslation()
  if (state.kind === 'loading') return <div className="boot">{t('tradePage.loadingSymbols')}</div>
  if (state.kind === 'error') {
    return (
      <div className="boot">
        {/* 本站按错误码给的文案；服务端原文只在「详情」里。读取可以放心重试，所以重试按钮总是给 */}
        <Notice kind="danger" title={t('tradePage.symbolsFailed', { message: describeError(state.error).message })} action={<Button size="sm" onClick={reload}>{t('action.retry')}</Button>}>
          <ErrorDetail error={state.error} />
        </Notice>
      </div>
    )
  }
  if (state.symbols.length === 0) return <div className="boot">{t('tradePage.noSymbols')}</div>
  return null
}

/** /trade：去上次看的合约（偏好里记着，且仍在合约表里），否则第一个。 */
export function TradeIndex() {
  const [state, reload] = useSymbols()
  if (state.kind !== 'ok' || state.symbols.length === 0) return <SymbolsGate state={state} reload={reload} />
  const last = getPref('lastSymbol')
  const target = state.symbols.find((s) => s.symbol === last) ?? (state.symbols[0] as SymbolInfo)
  return <Navigate to={tradePath(target.symbol)} replace />
}

export function TradePage() {
  const { t } = useTranslation()
  const { symbol = '' } = useParams()
  const { status } = useSession()
  const [state, reload] = useSymbols()
  // 上一次页面留下了登录痕迹、令牌还在换：等它，免得先按未登录连一遍再重连
  if (status === 'restoring' || status === 'leaving') return <SessionPending status={status} />
  if (state.kind !== 'ok' || state.symbols.length === 0) return <SymbolsGate state={state} reload={reload} />
  const sym = state.symbols.find((s) => s.symbol === symbol)
  if (sym === undefined) {
    return (
      <div className="boot" data-testid="unknown-symbol">
        <p>{t('tradePage.unknownSymbol', { symbol })}</p>
        <Link to={PATHS.markets}>{t('nav.markets')}</Link>
      </div>
    )
  }
  return <Board sym={sym} symbols={state.symbols} />
}

function TradeChartSlot() {
  const { token, activity } = useTradeData()
  return <ChartSlot accountFills={{ token, activity }} />
}

function Board({ sym, symbols }: { sym: SymbolInfo; symbols: SymbolInfo[] }) {
  const { authLost } = useSession()
  const account = useCurrentAccount()
  const live = useLive(account?.token ?? null, sym.symbol, authLost)
  // 浏览器标签标题：当前合约与最新价（6.7）
  usePageTitle(`${live.lastPrice === null ? '' : `${formatFixed(live.lastPrice, sym.priceScale)} `}${sym.symbol.replace('_', '/')}`)
  useEffect(() => {
    setPref('lastSymbol', sym.symbol)
  }, [sym.symbol])

  if(rust) return <LegacyLiveContext.Provider value={live}>
    <TradePageProvider key={sym.symbol} sym={sym} symbols={symbols}>
      <TradeLayout ticker={<TickerSlot/>} chart={<ChartSlot/>} book={<BookSlot/>}
        orderForm={account?<Ticket/>:<OrderFormSlot/>} bottom={account?<Activity/>:<BottomSlot/>} risk={account?<Funds/>:<RiskSlot/>}/>
    </TradePageProvider>
  </LegacyLiveContext.Provider>
  return (
    <LegacyLiveContext.Provider value={live}>
      <TradeBoundary sym={sym} symbols={symbols}>
        <TradePageProvider key={sym.symbol} sym={sym} symbols={symbols}>
          {live.error !== null && (
            <p className="errbar" role="alert">
              {live.error}
            </p>
          )}
          <TradeLayout
            ticker={<TickerSlot />}
            chart={<TradeChartSlot />}
            book={<BookSlot />}
            orderForm={<OrderFormSlot />}
            bottom={<BottomSlot />}
            risk={<RiskSlot />}
          />
        </TradePageProvider>
      </TradeBoundary>
    </LegacyLiveContext.Provider>
  )
}
