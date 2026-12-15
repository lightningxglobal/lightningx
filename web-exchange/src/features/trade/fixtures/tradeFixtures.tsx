// 交易包规格共用的夹具：契约示例（docs/web-api/openapi.yaml）经真解码器解出的余额、仓位、风险参数，
// 以及把下单区、底部页签、风险条包起来所需的上下文。
import { render } from '@testing-library/react'
import type { ReactElement } from 'react'
import { MemoryRouter } from 'react-router'
import { vi } from 'vitest'
import { balanceFromWire, positionsFromWire, type BalanceView, type PositionsView } from '../../../api/accountRead'
import { orderQuotaFromWire, type OrderQuota } from '../../../api/quota'
import { riskParamsFromWire, type RiskParams } from '../../../api/riskParams'
import type { OrderView, SymbolInfo } from '../../../api/types'
import type { Remote } from '../../../app/data/useRemote'
import { TradePageProvider } from '../../../app/trade/TradePageContext'
import { ToastProvider, TooltipProvider, type DataState } from '../../../shared/ui'
import { sym } from '../../../test/fixtures'
import { TradeDataContext, type TradeData } from '../tradeData'

export const BTC: SymbolInfo = sym('BTC_USDT')

type Json = Record<string, unknown>

export const balanceWire = (): Json => ({
  account: '2147483649', incarnation: '1', acct_seq: '88', event_time_ns: '1793500000000000000', status: [],
  liquidating: false, stale: false, causes: [{ kind: 'fill', id: '77' }],
  balances: [{ asset: 'USDT', asset_id: 3, bucket: 'trading_available', amount: '900.000000' }],
  risk: [{ asset: 'USDT', asset_id: 3, risk_state: 'healthy', cross_equity: '1000.000000', debt: '0.000000',
    cross_maintenance: '325.500000', cross_initial: '651.000000', cross_upl: '100.000000', cross_funding: '0.000000',
    free: '249.000000', margin_ratio: '0.3255' }],
  assets: [],
})

export const positionsWire = (): Json => ({
  account: '2147483649', incarnation: '1', acct_seq: '12', event_time_ns: '1793500000000000000', status: [],
  liquidating: false, stale: false, causes: [],
  positions: [{ symbol: 'BTC_USDT', instrument_id: 8, settle_asset: 'USDT', mode: 'cross', leverage: 10,
    net: '1.00000000', cost: '65000.000000', realized: '0.000000', isolated_margin: '0.000000', mark: '65100.00000',
    mark_upl: '100.000000', funding: '0.000000', maintenance: '325.500000', initial: '651.000000', equity: '0.000000',
    risk_state: 'healthy', liquidation_price: '58000.00000', entry_price: '65000.00000' }],
})

export const riskParamsWire = (): Json => ({
  release_id: '5', params_hash_prefix: '9f3a1c2b7d44e0a8', account_limits: { max_open_orders: 200 }, hard_max_open_orders_per_side: 65535,
  items: [{ symbol: 'BTC_USDT', limit_band_bps: 500, asset: 'USDT', asset_scale: 2, max_order_notional: '1000000.000000',
    max_open_orders: 50, default_leverage: 200, max_leverage: 200,
    brackets: [{ notional_up_to: '50000.000000', max_leverage: 200 }, { notional_up_to: '250000.000000', max_leverage: 100 },
      { notional_up_to: '1000000.000000', max_leverage: 50 }] }],
})

/** 契约示例（openapi getOrderQuota）：10 秒窗口已用 4 笔、还剩 2 笔。 */
export const orderQuotaWire = (): Json => ({ tier: 1, windows: [{ window_ms: 10000, limit: 6, used: 4, remaining: 2, reset_ms: 6200 }, { window_ms: 60000, limit: 100, used: 4, remaining: 96, reset_ms: 36200 }] })

export const balanceView = (patch: (w: Json) => void = () => undefined): BalanceView => { const w = balanceWire(); patch(w); return balanceFromWire(w) }
export const positionsView = (patch: (w: Json) => void = () => undefined): PositionsView => { const w = positionsWire(); patch(w); return positionsFromWire(w) }
export const riskParams = (): RiskParams => riskParamsFromWire(riskParamsWire())

export function remote<T>(data: T | null, state: DataState = data === null ? { kind: 'loading' } : { kind: 'ready' }): Remote<T> {
  return { data, state, reload: vi.fn(), setData: vi.fn() }
}

export const UNAVAILABLE: DataState = { kind: 'unavailable' }

export const orderRow = (id: bigint, extra: Partial<OrderView> = {}): OrderView => ({
  exchOrderId: id, clientOrderId: `c${id}`, symbol: 'BTC_USDT', side: 'SIDE_BUY', type: 'ORDER_TYPE_LIMIT', tif: 'TIME_IN_FORCE_GTC',
  price: 6500000000n, qty: 100000000n, filledQty: 0n, remainingQty: 100000000n, status: 'ORDER_STATUS_NEW', errCode: 0, errMsg: '', tsNs: 1791378410146652000n, ...extra,
})

/** 一份「账户读口、风险参数都开着」的数据；patch 覆盖其中几项。 */
export function tradeData(patch: Partial<TradeData> = {}): TradeData {
  return {
    token: 'tok-1',
    balance: remote(balanceView()),
    positions: remote(positionsView()),
    riskParams: remote(riskParams()),
    orderQuota: remote(orderQuotaFromWire(orderQuotaWire())),
    openOrders: remote<OrderView[]>([]),
    activity: 0,
    latestRejection: null,
    reportRejection: vi.fn(),
    intent: null,
    fillOrder: vi.fn(),
    ...patch,
  }
}

/** 一份「单进程后端」的数据：没有账户读口与风险参数。 */
export const bareData = (patch: Partial<TradeData> = {}): TradeData =>
  tradeData({ balance: remote<BalanceView>(null, UNAVAILABLE), positions: remote<PositionsView>(null, UNAVAILABLE), riskParams: remote<RiskParams>(null, UNAVAILABLE), orderQuota: remote<OrderQuota>(null, UNAVAILABLE), ...patch })

export function renderTrade(ui: ReactElement, data: TradeData = tradeData(), symbol: SymbolInfo = BTC) {
  return render(
    <MemoryRouter>
      <TooltipProvider>
        <ToastProvider>
          <TradePageProvider sym={symbol} symbols={[symbol]}>
            <TradeDataContext.Provider value={data}>{ui}</TradeDataContext.Provider>
          </TradePageProvider>
        </ToastProvider>
      </TooltipProvider>
    </MemoryRouter>,
  )
}
