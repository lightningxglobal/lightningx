// @vitest-environment jsdom
import { act, cleanup, fireEvent, screen, waitFor, within } from '@testing-library/react'
import { useState } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { PositionsView } from '../../api/accountRead'
import { ApiError } from '../../api/client'
import { riskParamsFromWire, type RiskParams } from '../../api/riskParams'
import { markCapability, resetCapabilitiesForTest } from '../../shared/errors/capability'
import { resetPrefsForTest, setPref } from '../../shared/prefs/prefs'
import { useTradePage } from '../../app/trade/TradePageContext'
import { OrderForm } from './OrderForm'
import { TradeDataContext, type TradeData } from './tradeData'
import { BTC, balanceView, bareData, orderRow, positionsView, remote, renderTrade, riskParams, riskParamsWire, tradeData } from './fixtures/tradeFixtures'

const lookupOrder = vi.fn()
vi.mock('../../api/orders', async (original) => ({
  ...await original<typeof import('../../api/orders')>(),
  lookupOrder: (...args: unknown[]) => lookupOrder(...args) as unknown,
}))
const placeOrder = vi.fn()
vi.mock('../../api/trading', () => ({
  placeOrder: (...a: unknown[]) => placeOrder(...a) as unknown,
  setLeverage: vi.fn(),
  setMarginMode: vi.fn(),
  cancelOrder: vi.fn(),
  cancelAllOrders: vi.fn(),
}))
let platform: 'RUNNING' | 'PAUSED' | 'UNKNOWN' = 'RUNNING'
vi.mock('../../app/streams/Platform', () => ({ usePlatformStatus: () => platform }))
let conn: 'connected' | 'connecting' | 'reconnecting' | null = 'connected'
vi.mock('../../app/streams/Streams', () => ({ useConnectionStatus: () => conn }))

beforeEach(() => {
  lookupOrder.mockReset()
  placeOrder.mockReset()
  placeOrder.mockResolvedValue({ exchOrderId: 7n, clientOrderId: 'web-x' })
  platform = 'RUNNING'
  conn = 'connected'
  resetPrefsForTest()
  setPref('confirmOrder', false)
})
afterEach(() => { cleanup(); resetCapabilitiesForTest() })

const price = () => screen.getByLabelText('Price (USDT)') as HTMLInputElement
const qty = () => screen.getByLabelText('Quantity') as HTMLInputElement
const type = (el: HTMLElement, value: string) => fireEvent.change(el, { target: { value } })
const submit = (name = /^Buy BTC$/) => screen.getByRole('button', { name })

describe('OrderForm: limit orders only', () => {
  it('has no market order control; side toggle is buy/sell with text, the submit button says the action', () => {
    renderTrade(<OrderForm sym={BTC} />)
    expect(screen.queryByText('Market')).toBeNull()
    const buy = screen.getByRole('button', { name: 'Buy' })
    const sell = screen.getByRole('button', { name: 'Sell' })
    expect(buy.getAttribute('aria-pressed')).toBe('true')
    fireEvent.click(sell)
    expect(sell.getAttribute('aria-pressed')).toBe('true')
    expect(buy.getAttribute('aria-pressed')).toBe('false')
    expect(submit(/^Sell BTC$/)).toBeTruthy()
  })

  it('validates tick, step and minimum instantly, next to the field, without clearing what was typed', () => {
    renderTrade(<OrderForm sym={BTC} />)
    type(price(), '65123.123456')
    expect(screen.getByText('Price can have at most 5 decimals')).toBeTruthy()
    type(price(), '65123.001')
    expect(screen.getByText('Price must be a multiple of 0.01000')).toBeTruthy()
    expect(price().getAttribute('aria-invalid')).toBe('true')
    type(qty(), '0.005')
    expect(screen.getByText(/Quantity must be at least 0.01000000/)).toBeTruthy()
    expect(price().value).toBe('65123.001')
    // 空的必填项在点提交之前不红一片
    cleanup()
    renderTrade(<OrderForm sym={BTC} />)
    expect(screen.queryByText('Enter a price')).toBeNull()
    fireEvent.click(submit())
    expect(screen.getByText('Enter a price')).toBeTruthy()
    expect(placeOrder).not.toHaveBeenCalled()
  })

  it('submits integers on the wire, with a web- client order id; the same content retried keeps the id, edited content gets a new one', async () => {
    placeOrder.mockRejectedValueOnce(new ApiError(429, { errCode: 3014, errMsg: 'x', retry: 'RETRY_AFTER_WAIT', retryAfterMs: 0n, requestId: 'r' }, 'x'))
    renderTrade(<OrderForm sym={BTC} />)
    type(price(), '65125.5')
    type(qty(), '1.2')
    fireEvent.click(submit())
    await screen.findByRole('button', { name: 'Retry' })
    const first = placeOrder.mock.calls[0]?.[1] as { clientOrderId: string; price: bigint; qty: bigint; reduceOnly: boolean; type: string }
    expect(first).toMatchObject({ price: 6512550000n, qty: 120000000n, reduceOnly: false, type: 'ORDER_TYPE_LIMIT' })
    expect(first.clientOrderId).toMatch(/^web-/)
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }))
    await waitFor(() => expect(placeOrder).toHaveBeenCalledTimes(2))
    expect((placeOrder.mock.calls[1]?.[1] as { clientOrderId: string }).clientOrderId).toBe(first.clientOrderId)
    expect(await screen.findByText('Order accepted')).toBeTruthy()
    // 成功之后数量清空，再下一张是新的键
    type(qty(), '0.5')
    fireEvent.click(submit())
    await waitFor(() => expect(placeOrder).toHaveBeenCalledTimes(3))
    expect((placeOrder.mock.calls[2]?.[1] as { clientOrderId: string }).clientOrderId).not.toBe(first.clientOrderId)
  })

  it('checks an uncertain submission by its original ID and cannot resubmit it after a terminal result', async () => {
    const apiError = (status: number, errCode: number, retry: 'RETRY_AFTER_OWN_ACTION' | 'RETRY_AFTER_WAIT') =>
      new ApiError(status, { errCode, errMsg: 'pending', retry, retryAfterMs: 0n, requestId: 'req-1' }, 'pending')
    placeOrder.mockRejectedValueOnce(apiError(409, 6013, 'RETRY_AFTER_OWN_ACTION'))
    lookupOrder.mockRejectedValueOnce(apiError(409, 6012, 'RETRY_AFTER_WAIT'))
    renderTrade(<OrderForm sym={BTC} />)
    type(price(), '65125.5')
    type(qty(), '1')
    fireEvent.click(submit())
    const check = await screen.findByRole('button', { name: 'Check order status' })
    const originalID = placeOrder.mock.calls[0]?.[1].clientOrderId
    expect(screen.queryByRole('button', { name: 'Retry' })).toBeNull()
    fireEvent.submit(submit().closest('form') as HTMLFormElement)
    expect(placeOrder).toHaveBeenCalledTimes(1)
    fireEvent.click(check)
    await waitFor(() => expect(lookupOrder).toHaveBeenCalledWith(expect.any(String), originalID))
    expect(await screen.findByText('Order result pending confirmation')).toBeTruthy()
    lookupOrder.mockResolvedValueOnce(orderRow(7n, { clientOrderId: originalID, status: 'ORDER_STATUS_FILLED' }))
    fireEvent.click(check)
    expect(await screen.findByText('Order status: Filled')).toBeTruthy()
    expect(qty().value).toBe('')
    fireEvent.submit(submit().closest('form') as HTMLFormElement)
    expect(placeOrder).toHaveBeenCalledTimes(1)
  })

  it('finds an uncertain submission whose draft was edited before its response arrived', async () => {
    let rejectPlace: (error: ApiError) => void = () => undefined
    placeOrder.mockReturnValueOnce(new Promise((_, reject) => { rejectPlace = reject }))
    renderTrade(<OrderForm sym={BTC} />)
    type(price(), '65125.5')
    type(qty(), '1')
    fireEvent.click(submit())
    const originalID = placeOrder.mock.calls[0]?.[1].clientOrderId
    type(qty(), '2')
    await act(async () => rejectPlace(new ApiError(0, null, 'Lost acknowledgement', 'network')))
    lookupOrder.mockResolvedValueOnce(orderRow(7n, { clientOrderId: originalID, status: 'ORDER_STATUS_FILLED' }))
    fireEvent.click(await screen.findByRole('button', { name: 'Check order status' }))
    expect(await screen.findByText('Order status: Filled')).toBeTruthy()
    expect(qty().value).toBe('2')
    expect(placeOrder).toHaveBeenCalledTimes(1)
  })

  it('ignores a late lookup for an edited submission and leaves a known 9003 retry available', async () => {
    placeOrder.mockRejectedValueOnce(new ApiError(0, null, 'Connection closed', 'network'))
    let finish: (order: ReturnType<typeof orderRow>) => void = () => undefined
    lookupOrder.mockReturnValueOnce(new Promise((resolve) => { finish = resolve }))
    renderTrade(<OrderForm sym={BTC} />)
    type(price(), '65125.5')
    type(qty(), '1')
    fireEvent.click(submit())
    fireEvent.click(await screen.findByRole('button', { name: 'Check order status' }))
    const originalID = placeOrder.mock.calls[0]?.[1].clientOrderId
    type(qty(), '2')
    await act(async () => finish(orderRow(7n, { clientOrderId: originalID, status: 'ORDER_STATUS_FILLED' })))
    expect(qty().value).toBe('2')
    expect(screen.queryByText('Order status: Filled')).toBeNull()

    placeOrder.mockRejectedValueOnce(new ApiError(503, { errCode: 9003, errMsg: 'unavailable', retry: 'RETRY_BACKOFF', retryAfterMs: 0n, requestId: 'req-2' }, 'unavailable'))
    fireEvent.click(submit())
    expect(await screen.findByRole('button', { name: 'Retry' })).toBeTruthy()
    expect(screen.queryByRole('button', { name: 'Check order status' })).toBeNull()
    expect(placeOrder.mock.calls[1]?.[1].clientOrderId).not.toBe(originalID)
  })

  it('shows an immediate refusal and asks history to catch up after a server margin rejection', async () => {
    const reportRejection = vi.fn()
    placeOrder.mockRejectedValueOnce(new ApiError(422, { errCode: 3001, errMsg: 'margin', retry: 'RETRY_AFTER_OWN_ACTION', retryAfterMs: 0n, requestId: 'r' }, 'margin'))
    renderTrade(<OrderForm sym={BTC} />, tradeData({ reportRejection }))
    type(price(), '46548')
    type(qty(), '0.2')
    fireEvent.click(submit())
    expect(await screen.findByText('Order rejected')).toBeTruthy()
    expect(reportRejection).toHaveBeenCalledWith(placeOrder.mock.calls[0]?.[1].clientOrderId)
    expect(placeOrder).toHaveBeenCalledTimes(1)
  })

  it('the click puts the button into its busy state synchronously and a second click does not send again', async () => {
    let release: () => void = () => undefined
    placeOrder.mockReturnValue(new Promise((r) => { release = () => r({ exchOrderId: 1n, clientOrderId: 'web-x' }) }))
    renderTrade(<OrderForm sym={BTC} />)
    type(price(), '65125.5')
    type(qty(), '1')
    fireEvent.click(submit())
    expect(submit().getAttribute('aria-busy')).toBe('true')
    fireEvent.click(submit())
    expect(placeOrder).toHaveBeenCalledTimes(1)
    await act(async () => release())
    await screen.findByText('Order accepted')
  })

  it('asks for confirmation by default, and always for a reduce-only order', async () => {
    setPref('confirmOrder', true)
    renderTrade(<OrderForm sym={BTC} />)
    type(price(), '65125.5')
    type(qty(), '1')
    fireEvent.click(submit())
    const dialog = await screen.findByRole('alertdialog')
    expect(dialog.textContent).toContain('Buy 1.00000000 BTC @ 65125.50000 USDT')
    expect(placeOrder).not.toHaveBeenCalled()
    fireEvent.click(within(dialog).getByRole('button', { name: 'Place order' }))
    await waitFor(() => expect(placeOrder).toHaveBeenCalledTimes(1))

    cleanup()
    setPref('confirmOrder', false)
    renderTrade(<OrderForm sym={BTC} />)
    fireEvent.click(screen.getByRole('checkbox', { name: 'Reduce-only' }))
    type(price(), '65125.5')
    type(qty(), '1')
    fireEvent.click(submit())
    expect(await screen.findByRole('alertdialog')).toBeTruthy()
    expect(placeOrder).toHaveBeenCalledTimes(1)
  })

  it('shows the site copy for a server rejection, and for 2015 hints at the email with a way to verify it', async () => {
    placeOrder.mockRejectedValue(new ApiError(403, { errCode: 2015, errMsg: '权限不足', retry: 'RETRY_NEVER', retryAfterMs: 0n, requestId: 'r' }, 'x'))
    renderTrade(<OrderForm sym={BTC} />)
    type(price(), '65125.5')
    type(qty(), '1')
    fireEvent.click(submit())
    expect(await screen.findByText(/may not be verified yet/)).toBeTruthy()
    expect(screen.queryByText('权限不足')).toBeNull()
    expect(screen.getByRole('link', { name: 'Verify your email' }).getAttribute('href')).toBe('/verify-email')
  })
})

describe('OrderForm: click-through and the account read endpoints', () => {
  function PickButton() {
    const { pickPrice, requestSide } = useTradePage()
    return <><button onClick={() => pickPrice(6512550000n)}>pick</button><button onClick={() => requestSide('SIDE_SELL')}>sell-intent</button></>
  }
  it('a price picked from the book and the mobile sell button flow into the form', () => {
    renderTrade(<><PickButton /><OrderForm sym={BTC} /></>)
    fireEvent.click(screen.getByText('pick'))
    expect(price().value).toBe('65125.50000')
    fireEvent.click(screen.getByText('sell-intent'))
    expect(screen.getByRole('button', { name: 'Sell' }).getAttribute('aria-pressed')).toBe('true')
  })

  it('a close-position intent fills side, price, quantity and reduce-only', () => {
    // 平仓按钮在底部页签里点：下单区已经挂着，填单经共享数据里的 intent 递过来
    function Harness() {
      const [intent, setIntent] = useState<TradeData['intent']>(null)
      return (
        <TradeDataContext.Provider value={tradeData({ intent })}>
          <button onClick={() => setIntent({ seq: 1, symbol: 'BTC_USDT', side: 'SIDE_SELL', price: '65100.00000', qty: '1.00000000', reduceOnly: true })}>close</button>
          <OrderForm sym={BTC} />
        </TradeDataContext.Provider>
      )
    }
    renderTrade(<Harness />)
    fireEvent.click(screen.getByText('close'))
    expect(price().value).toBe('65100.00000')
    expect(qty().value).toBe('1.00000000')
    expect(screen.getByRole('checkbox', { name: 'Reduce-only' }).getAttribute('aria-checked')).toBe('true')
    expect(submit(/^Sell BTC$/)).toBeTruthy()
  })

  it('shows available funds, order value and the nominal margin reference when the read endpoints exist', () => {
    renderTrade(<OrderForm sym={BTC} />)
    expect(screen.getByText('Available').nextElementSibling?.textContent).toContain('249.00')
    type(price(), '100')
    type(qty(), '2')
    expect(screen.getByText('Order value').nextElementSibling?.textContent).toContain('≈ 200.00')
    // 杠杆取自仓位行：10x，保证金 = 200 ÷ 10
    expect(screen.getByText('Nominal margin reference').nextElementSibling?.textContent).toContain('≈ 20.00')
    expect(screen.getByText(/Order value ÷ leverage/)).toBeTruthy()
  })

  it('explains reservation factors even when the nominal margin is below available funds', () => {
    const params = riskParams()
    const balance = balanceView((wire) => { ((wire['risk'] as Record<string, unknown>[])[0] as Record<string, unknown>)['free'] = '102.892457' })
    renderTrade(<OrderForm sym={BTC} />, tradeData({
      balance: remote(balance),
      positions: remote(positionsView((wire) => { wire['positions'] = [] })),
      riskParams: remote({ ...params, items: params.items.map((item) => ({ ...item, assetScale: 6 })) }),
    }))
    expect(screen.queryByText(/Order value ÷ leverage/)).toBeNull()
    fireEvent.click(screen.getByRole('button', { name: 'Sell' }))
    type(price(), '48223')
    type(qty(), '0.4')
    expect(screen.getByText('Available').nextElementSibling?.textContent).toContain('102.892457')
    expect(screen.getByText('Nominal margin reference').nextElementSibling?.textContent).toContain('≈ 96.44600')
    expect(screen.getByText(/fees, mark price, positions, and open orders/)).toBeTruthy()
    expect(screen.queryByText(/exceeds your available/)).toBeNull()
    expect((submit(/^Sell BTC$/) as HTMLButtonElement).disabled).toBe(false)
  })

  it('explains the possible fee reserve for a valid reduce-only draft without guessing leverage', () => {
    renderTrade(<OrderForm sym={BTC} />, bareData())
    fireEvent.click(screen.getByRole('checkbox', { name: 'Reduce-only' }))
    expect(screen.queryByText(/including any required fee reserve/)).toBeNull()
    type(price(), '100')
    type(qty(), '2')
    expect(screen.queryByText('Nominal margin reference')).toBeNull()
    expect(screen.getByText(/including any required fee reserve/)).toBeTruthy()
  })

  it('shows nothing it cannot know: no balance endpoint means no available row, no margin estimate, quick amounts off with the reason', () => {
    renderTrade(<OrderForm sym={BTC} />, bareData())
    expect(screen.queryByText('Available')).toBeNull()
    type(price(), '100')
    type(qty(), '2')
    expect(screen.queryByText('Nominal margin reference')).toBeNull()
    expect(screen.queryByText(/Order value ÷ leverage/)).toBeNull()
    expect(screen.getByRole('button', { name: '25%' }).hasAttribute('disabled')).toBe(true)
    expect(screen.getByText(/no balance read endpoint/)).toBeTruthy()
  })

  it('quick amounts: available × leverage × share ÷ price, floored to the step; reduce-only uses the position', () => {
    renderTrade(<OrderForm sym={BTC} />)
    type(price(), '100.00')
    fireEvent.click(screen.getByRole('button', { name: '100%' }))
    expect(qty().value).toBe('24.90000000')
    fireEvent.click(screen.getByRole('button', { name: '25%' }))
    expect(qty().value).toBe('6.22000000')
    // 只减仓：买单要对着空头，当前是 1 BTC 多头，所以买方向不可用、卖方向取持仓的百分比
    fireEvent.click(screen.getByRole('checkbox', { name: 'Reduce-only' }))
    expect(screen.getByText(/opposite side of the position/)).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: 'Sell' }))
    fireEvent.click(screen.getByRole('button', { name: '50%' }))
    expect(qty().value).toBe('0.50000000')
  })

  it('quick amounts are off while the risk state is unknown, and without a price', () => {
    const data = tradeData({ balance: remote(balanceView((w) => { ((w['risk'] as Record<string, unknown>[])[0] as Record<string, unknown>)['risk_state'] = 'unknown' })) })
    renderTrade(<OrderForm sym={BTC} />, data)
    expect(screen.getByText(/Enter a valid price first/)).toBeTruthy()
    type(price(), '100.00')
    expect(screen.getByText(/risk state is unknown/)).toBeTruthy()
    expect(screen.getByRole('button', { name: '25%' }).hasAttribute('disabled')).toBe(true)
  })

  it('warns, but does not block, on an order above the funds, the per-order cap and the open-order cap', async () => {
    const data = tradeData({ openOrders: remote(Array.from({ length: 50 }, (_, i) => orderRow(BigInt(i + 1)))) })
    renderTrade(<OrderForm sym={BTC} />, data)
    type(price(), '65000.00')
    type(qty(), '100')
    expect(screen.getByText(/above the per-order limit of 1,000,000.00 USDT/)).toBeTruthy()
    expect(screen.getByText(/exceeds your available 249.00 USDT/)).toBeTruthy()
    expect(screen.getByText(/open-order limit of 50/)).toBeTruthy()
    fireEvent.click(submit())
    await waitFor(() => expect(placeOrder).toHaveBeenCalledTimes(1))
  })

  const chipOn = () => screen.getByRole('button', { name: /adjust leverage and margin mode/i })
  const chipOff = () => screen.getByRole('button', { name: /^Leverage\s*—$/ })

  it('the leverage control is always there: enabled with the mode and leverage in its name, opens the dialog', () => {
    renderTrade(<OrderForm sym={BTC} />)
    const chip = chipOn()
    expect(chip.getAttribute('aria-disabled')).toBe('false')
    expect(chip.getAttribute('aria-label')).toBe('Cross 10x · Adjust leverage and margin mode') // 名称以可见文字开头
    expect(chip.textContent).toContain('Cross')
    expect(chip.textContent).toContain('10x')
    fireEvent.click(chip)
    expect(screen.getByRole('dialog', { name: /leverage and margin mode/ })).toBeTruthy()
  })

  it('without the read endpoints the control stays visible but disabled; the reason is its description, not its name; nothing opens', () => {
    renderTrade(<OrderForm sym={BTC} />, bareData())
    const chip = chipOff()
    expect(chip.getAttribute('aria-disabled')).toBe('true')
    expect(chip.hasAttribute('aria-label')).toBe(false)
    expect(chip.textContent).toContain('—')
    const why = document.getElementById(chip.getAttribute('aria-describedby') ?? '')
    expect(why?.textContent).toBe('Leverage settings are not available in this environment.')
    fireEvent.click(chip)
    expect(screen.queryByRole('dialog')).toBeNull()
  })

  it('when the positions read failed the mode and leverage are unknown: no default "Cross", no default leverage in the estimates', () => {
    const data = tradeData({ positions: remote<PositionsView>(null, { kind: 'error', message: 'x' }) })
    renderTrade(<OrderForm sym={BTC} />, data)
    expect(chipOff().textContent).not.toContain('Cross')
    type(price(), '100.00')
    type(qty(), '2')
    expect(screen.queryByText('Nominal margin reference')).toBeNull() // 没有杠杆就不估保证金
    expect(screen.getByRole('button', { name: '25%' }).hasAttribute('disabled')).toBe(true)
    expect(screen.getByText(/Leverage is unknown/)).toBeTruthy()
  })

  it('when the positions read succeeded but this contract has no row, the default mode and the default leverage apply', () => {
    const none = tradeData({ positions: remote(positionsView((w) => { w['positions'] = [] })) })
    renderTrade(<OrderForm sym={BTC} />, none)
    expect(chipOn().getAttribute('aria-label')).toBe('Cross 200x · Adjust leverage and margin mode') // 风险参数的默认杠杆
  })

  it('a deployment that answered 404 to the leverage command disables the control too', () => {
    markCapability('user-command', 'unavailable')
    renderTrade(<OrderForm sym={BTC} />)
    expect(chipOff().getAttribute('aria-disabled')).toBe('true')
  })

  it('a leverage change reaches the estimates at once: order value ÷ leverage, and the quick amounts', () => {
    function Harness() {
      const [lev, setLev] = useState(10)
      const data = tradeData({ positions: remote(positionsView((w) => { ((w['positions'] as Record<string, unknown>[])[0] as Record<string, unknown>)['leverage'] = lev })) })
      return <TradeDataContext.Provider value={data}><button onClick={() => setLev(20)}>x20</button><OrderForm sym={BTC} /></TradeDataContext.Provider>
    }
    renderTrade(<Harness />)
    type(price(), '100.00')
    type(qty(), '2')
    expect(screen.getByText('Nominal margin reference').nextElementSibling?.textContent).toContain('≈ 20.00')
    fireEvent.click(screen.getByRole('button', { name: '100%' }))
    expect(qty().value).toBe('24.90000000')
    fireEvent.click(screen.getByText('x20'))
    expect(chipOn().textContent).toContain('20x')
    // 数量还是 24.9：订单价值 2,490 不变，占用保证金从 ÷10 变成 ÷20
    expect(screen.getByText('Nominal margin reference').nextElementSibling?.textContent).toContain('≈ 124.50')
    fireEvent.click(screen.getByRole('button', { name: '100%' }))
    expect(qty().value).toBe('49.80000000')
  })
})

describe('OrderForm: order quota', () => {
  it('shows the quota under the submit button and re-reads it after our own order, accepted or refused', async () => {
    const data = tradeData()
    renderTrade(<OrderForm sym={BTC} />, data)
    expect(screen.getByTestId('order-quota').textContent).toContain('2 / 6 left')
    type(price(), '65125.5')
    type(qty(), '1')
    fireEvent.click(submit())
    await waitFor(() => expect(data.orderQuota.reload).toHaveBeenCalledTimes(1))
    placeOrder.mockRejectedValueOnce(new ApiError(429, { errCode: 3014, errMsg: 'x', retry: 'RETRY_AFTER_WAIT', retryAfterMs: 4000n, requestId: 'r' }, 'x'))
    type(qty(), '2')
    fireEvent.click(submit())
    await waitFor(() => expect(data.orderQuota.reload).toHaveBeenCalledTimes(2))
  })
})

describe('OrderForm: when ordering is not possible', () => {
  it('a paused platform disables ordering and says so', () => {
    platform = 'PAUSED'
    renderTrade(<OrderForm sym={BTC} />)
    expect(submit().hasAttribute('disabled')).toBe(true)
    expect(screen.getByText(/Trading is paused on the platform/)).toBeTruthy()
  })

  it('an unknown platform state only informs: ordering stays possible', () => {
    platform = 'UNKNOWN'
    renderTrade(<OrderForm sym={BTC} />)
    expect(submit().hasAttribute('disabled')).toBe(false)
  })

  it('a halted contract disables ordering', () => {
    renderTrade(<OrderForm sym={{ ...BTC, tradingState: 'HALTED' }} />)
    expect(submit().hasAttribute('disabled')).toBe(true)
    expect(screen.getByText(/halted or not listed/)).toBeTruthy()
  })

  it('a close-only contract forces reduce-only and says why', () => {
    renderTrade(<OrderForm sym={{ ...BTC, tradingState: 'CLOSE_ONLY' }} />, tradeData({ positions: remote(positionsView()) }))
    const box = screen.getByRole('checkbox', { name: 'Reduce-only' })
    expect(box.getAttribute('aria-checked')).toBe('true')
    expect(box.hasAttribute('disabled')).toBe(true)
    expect(screen.getByText(/close-only right now/)).toBeTruthy()
  })
})


const failWait = () => new ApiError(429, { errCode: 3014, errMsg: 'x', retry: 'RETRY_AFTER_WAIT', retryAfterMs: 0n, requestId: 'r' }, 'x')

describe('OrderForm: retry re-sends exactly the submission that failed', () => {
  function Harness() {
    const [, force] = useState(0)
    const { pickPrice, requestSide } = useTradePage()
    return (
      <>
        <button onClick={() => { conn = 'reconnecting'; force((n) => n + 1) }}>drop</button>
        <button onClick={() => { platform = 'PAUSED'; force((n) => n + 1) }}>pause</button>
        <button onClick={() => pickPrice(6600000000n)}>pick</button>
        <button onClick={() => requestSide('SIDE_SELL')}>sell-intent</button>
        <OrderForm sym={BTC} />
      </>
    )
  }
  const failOnce = async () => {
    placeOrder.mockRejectedValueOnce(failWait())
    renderTrade(<Harness />)
    type(price(), '65125.5')
    type(qty(), '1')
    fireEvent.click(submit())
    await screen.findByRole('button', { name: 'Retry' })
  }

  it('retry sends the failed request body and client order id even after the visible fields were changed behind it', async () => {
    await failOnce()
    const first = placeOrder.mock.calls[0]?.[1] as { clientOrderId: string; price: bigint; qty: bigint }
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }))
    await waitFor(() => expect(placeOrder).toHaveBeenCalledTimes(2))
    expect(placeOrder.mock.calls[1]?.[1]).toMatchObject({ clientOrderId: first.clientOrderId, price: first.price, qty: first.qty, side: 'SIDE_BUY', reduceOnly: false })
  })

  it('changing the form by any route (typing, a picked book price, the phone sell button) removes the retry button', async () => {
    await failOnce()
    fireEvent.click(screen.getByText('pick'))
    expect(screen.queryByRole('button', { name: 'Retry' })).toBeNull()
    cleanup()
    placeOrder.mockReset().mockRejectedValueOnce(failWait())
    await failOnce()
    fireEvent.click(screen.getByText('sell-intent'))
    expect(screen.queryByRole('button', { name: 'Retry' })).toBeNull()
    cleanup()
    placeOrder.mockReset().mockRejectedValueOnce(failWait())
    await failOnce()
    type(qty(), '2')
    expect(screen.queryByRole('button', { name: 'Retry' })).toBeNull()
  })

  it('no retry while the connection is reconnecting or the platform is paused', async () => {
    await failOnce()
    fireEvent.click(screen.getByText('drop'))
    expect(screen.queryByRole('button', { name: 'Retry' })).toBeNull()
    expect(placeOrder).toHaveBeenCalledTimes(1)
    cleanup()
    conn = 'connected'
    placeOrder.mockReset().mockRejectedValueOnce(failWait())
    await failOnce()
    fireEvent.click(screen.getByText('pause'))
    expect(screen.queryByRole('button', { name: 'Retry' })).toBeNull()
  })

  it('retry goes through the same confirmation as the first send', async () => {
    setPref('confirmOrder', true)
    placeOrder.mockRejectedValueOnce(failWait())
    renderTrade(<Harness />)
    type(price(), '65125.5')
    type(qty(), '1')
    fireEvent.click(submit())
    fireEvent.click(within(await screen.findByRole('alertdialog')).getByRole('button', { name: 'Place order' }))
    fireEvent.click(await screen.findByRole('button', { name: 'Retry' }))
    const dialog = await screen.findByRole('alertdialog')
    expect(dialog.textContent).toContain('Buy 1.00000000 BTC @ 65125.50000 USDT')
    expect(placeOrder).toHaveBeenCalledTimes(1)
    fireEvent.click(within(dialog).getByRole('button', { name: 'Place order' }))
    await waitFor(() => expect(placeOrder).toHaveBeenCalledTimes(2))
  })
})

describe('OrderForm: trading states, intents and limits', () => {
  it('only TRADING (or close-only) trades: any other value is treated as not tradable', () => {
    for (const state of ['HALTED', 'NOT_LISTED', 'SUSPENDED', 'PRE_OPEN', '']) {
      const { unmount } = renderTrade(<OrderForm sym={{ ...BTC, tradingState: state }} />)
      expect(submit().hasAttribute('disabled'), state).toBe(true)
      unmount()
    }
    renderTrade(<OrderForm sym={BTC} />)
    expect(submit().hasAttribute('disabled')).toBe(false)
  })

  it('reduce-only forced by close-only is not left ticked when the contract goes back to TRADING', () => {
    function Harness() {
      const [state, setState] = useState('CLOSE_ONLY')
      return <><button onClick={() => setState('TRADING')}>reopen</button><OrderForm sym={{ ...BTC, tradingState: state }} /></>
    }
    renderTrade(<Harness />)
    expect(screen.getByRole('checkbox', { name: 'Reduce-only' }).getAttribute('aria-checked')).toBe('true')
    fireEvent.click(screen.getByText('reopen'))
    expect(screen.getByRole('checkbox', { name: 'Reduce-only' }).getAttribute('aria-checked')).toBe('false')
  })

  it('a fill-order intent for another contract is ignored', () => {
    function Harness() {
      const [intent, setIntent] = useState<TradeData['intent']>(null)
      return (
        <TradeDataContext.Provider value={tradeData({ intent })}>
          <button onClick={() => setIntent({ seq: 1, symbol: 'ETH_USDT', side: 'SIDE_SELL', price: '3250.0000', qty: '1.000000', reduceOnly: true })}>close-eth</button>
          <OrderForm sym={BTC} />
        </TradeDataContext.Provider>
      )
    }
    renderTrade(<Harness />)
    fireEvent.click(screen.getByText('close-eth'))
    expect(price().value).toBe('')
    expect(screen.getByRole('button', { name: 'Buy' }).getAttribute('aria-pressed')).toBe('true')
    expect(screen.getByRole('checkbox', { name: 'Reduce-only' }).getAttribute('aria-checked')).toBe('false')
  })

  it('reconnecting disables the whole form with the reason on screen', () => {
    conn = 'reconnecting'
    renderTrade(<OrderForm sym={BTC} />)
    expect(submit().hasAttribute('disabled')).toBe(true)
    expect(price().hasAttribute('disabled')).toBe(true)
    expect(screen.getByRole('button', { name: '25%' }).hasAttribute('disabled')).toBe(true)
    expect(screen.getByText(/out of date, reconnecting/)).toBeTruthy()
  })

  it('quick amounts never exceed the contract\'s max_qty_limit', () => {
    renderTrade(<OrderForm sym={{ ...BTC, maxQtyLimit: 1000000000n }} />)
    type(price(), '100.00')
    fireEvent.click(screen.getByRole('button', { name: '100%' }))
    expect(qty().value).toBe('10.00000000')
  })

  it('the account-level open-order limit warns too, using the smaller of the two limits', () => {
    const rp = tradeData().riskParams
    const params = rp.data as NonNullable<typeof rp.data>
    const tight = remote<RiskParams>({ ...params, accountLimits: { maxOpenOrders: 3 } })
    renderTrade(<OrderForm sym={BTC} />, tradeData({ riskParams: tight, openOrders: remote([orderRow(1n), orderRow(2n), orderRow(3n)]) }))
    type(price(), '100.00')
    type(qty(), '1')
    expect(screen.getByText(/open-order limit of 3/)).toBeTruthy()
  })
})

function marketRiskParams(): RiskParams {
  const raw = riskParamsWire()
  const [item] = raw['items'] as Record<string, unknown>[]
  if (item === undefined) throw new Error('Missing BTC fixture')
  item['market_order'] = { enabled: true, protection_band_bps: 150, min_qty: '0.00500000', max_qty: '0.50000000', qty_step: '0.00500000' }
  return riskParamsFromWire(raw)
}

describe('OrderForm: protected market orders', () => {
  it('uses the market quantity grid and sends a price-less IOC', async () => {
    renderTrade(<OrderForm sym={BTC} />, tradeData({ riskParams: remote(marketRiskParams()) }))
    type(price(), '65125.5')
    fireEvent.click(screen.getByRole('button', { name: 'Market' }))
    expect(screen.queryByLabelText('Price (USDT)')).toBeNull()
    expect(screen.getByText(/1.50% price protection/)).toBeTruthy()
    expect((screen.getByRole('button', { name: '25%' }) as HTMLButtonElement).disabled).toBe(true)
    type(qty(), '0.505')
    expect(screen.getByText('Quantity cannot exceed 0.50000000')).toBeTruthy()
    fireEvent.click(submit())
    expect(placeOrder).not.toHaveBeenCalled()
    type(qty(), '0.005')
    fireEvent.click(submit())
    await waitFor(() => expect(placeOrder).toHaveBeenCalledTimes(1))
    expect(placeOrder.mock.calls[0]?.[1]).toMatchObject({
      type: 'ORDER_TYPE_MARKET', tif: 'TIME_IN_FORCE_IOC', price: null, qty: 500000n,
    })
    fireEvent.click(screen.getByRole('button', { name: 'Limit' }))
    expect(price().value).toBe('65125.5')
  })

  it('retries the original market IOC without adding a price', async () => {
    placeOrder.mockRejectedValueOnce(new ApiError(503, { errCode: 9003, errMsg: 'unavailable', retry: 'RETRY_BACKOFF', retryAfterMs: 0n, requestId: 'r' }, 'x'))
    renderTrade(<OrderForm sym={BTC} />, tradeData({ riskParams: remote(marketRiskParams()) }))
    fireEvent.click(screen.getByRole('button', { name: 'Market' }))
    type(qty(), '0.005')
    fireEvent.click(submit())
    fireEvent.click(await screen.findByRole('button', { name: 'Retry' }))
    await waitFor(() => expect(placeOrder).toHaveBeenCalledTimes(2))
    expect(placeOrder.mock.calls[0]?.[1]).toMatchObject({ type: 'ORDER_TYPE_MARKET', tif: 'TIME_IN_FORCE_IOC', price: null })
    expect(placeOrder.mock.calls[1]).toEqual(placeOrder.mock.calls[0])
  })

  it('does not turn a draft market order into a limit order when capability disappears', () => {
    function Harness() {
      const [available, setAvailable] = useState(true)
      const { pickPrice, requestSide } = useTradePage()
      const risk = remote(available ? marketRiskParams() : riskParams())
      const withdrawCapability = () => {
        setAvailable(false)
        pickPrice(6512600000n)
        requestSide('SIDE_SELL')
      }
      return (
        <TradeDataContext.Provider value={tradeData({ riskParams: risk })}>
          <button type="button" onClick={withdrawCapability}>Remove market capability</button>
          <OrderForm sym={BTC} />
        </TradeDataContext.Provider>
      )
    }
    renderTrade(<Harness />)
    type(price(), '65125.5')
    fireEvent.click(screen.getByRole('button', { name: 'Market' }))
    type(qty(), '0.02')
    fireEvent.click(screen.getByRole('button', { name: 'Remove market capability' }))
    expect(screen.queryByRole('button', { name: 'Market' })).toBeNull()
    fireEvent.click(submit(/^Sell BTC$/))
    expect(placeOrder).not.toHaveBeenCalled()
    fireEvent.click(screen.getByRole('button', { name: 'Limit' }))
    expect(price().value).toBe('65126.00000')
    expect(qty().value).toBe('')
  })

  it('ignores a late market acknowledgement from the account that was switched away', async () => {
    let resolvePlace: (result: { exchOrderId: bigint; clientOrderId: string }) => void = () => undefined
    placeOrder.mockReturnValueOnce(new Promise((resolve) => { resolvePlace = resolve }))
    function Harness() {
      const [token, setToken] = useState('tok-1')
      return (
        <TradeDataContext.Provider value={tradeData({ token, riskParams: remote(marketRiskParams()) })}>
          <button type="button" onClick={() => setToken('tok-2')}>Switch account</button>
          <OrderForm sym={BTC} />
        </TradeDataContext.Provider>
      )
    }
    renderTrade(<Harness />)
    fireEvent.click(screen.getByRole('button', { name: 'Market' }))
    type(qty(), '0.005')
    fireEvent.click(submit())
    expect(placeOrder.mock.calls[0]?.[0]).toBe('tok-1')
    fireEvent.click(screen.getByRole('button', { name: 'Switch account' }))
    type(qty(), '0.1')
    await act(async () => resolvePlace({ exchOrderId: 7n, clientOrderId: 'web-x' }))
    expect(screen.queryByText('Order accepted')).toBeNull()
    expect(qty().value).toBe('0.1')
  })

  it('hides the market selector when a failed refresh retains stale capability', () => {
    const params = remote(marketRiskParams(), { kind: 'error', message: 'Unavailable' })
    renderTrade(<OrderForm sym={BTC} />, tradeData({ riskParams: params }))
    expect(screen.queryByRole('button', { name: 'Market' })).toBeNull()
    expect(price()).toBeTruthy()
  })
})
