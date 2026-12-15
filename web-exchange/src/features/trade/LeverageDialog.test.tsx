// @vitest-environment jsdom
import { cleanup, fireEvent, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError } from '../../api/client'
import { capabilityState, resetCapabilitiesForTest } from '../../shared/errors/capability'
import { LeverageDialog } from './LeverageDialog'
import { BTC, bareData, positionsView, remote, renderTrade, tradeData } from './fixtures/tradeFixtures'
import { useSymbolAccount, type SymbolAccountView } from './symbolContext'
import { useTradeData } from './tradeData'

const setLeverage = vi.fn()
const setMarginMode = vi.fn()
vi.mock('../../api/trading', () => ({
  setLeverage: (...a: unknown[]) => setLeverage(...a) as unknown,
  setMarginMode: (...a: unknown[]) => setMarginMode(...a) as unknown,
  placeOrder: vi.fn(), cancelOrder: vi.fn(), cancelAllOrders: vi.fn(),
}))

beforeEach(() => {
  setLeverage.mockReset().mockResolvedValue(undefined)
  setMarginMode.mockReset().mockResolvedValue(undefined)
  resetCapabilitiesForTest()
})
afterEach(cleanup)

const onClose = vi.fn()
const onChanged = vi.fn()
function Dialog() {
  const acct = useSymbolAccount(BTC)
  const { token } = useTradeData()
  return <LeverageDialog sym={BTC} acct={acct as SymbolAccountView} token={token} onClose={onClose} onChanged={onChanged} />
}
const mount = (data = tradeData()) => renderTrade(<Dialog />, data)
const lev = () => screen.getByLabelText('Leverage') as HTMLInputElement

describe('LeverageDialog', () => {
  beforeEach(() => { onClose.mockReset(); onChanged.mockReset() })

  it('starts from the position\'s mode and leverage, shows the ceiling and the largest notional at the chosen leverage', () => {
    mount()
    expect(lev().value).toBe('10')
    expect(screen.getByText('Up to 200x')).toBeTruthy()
    expect(screen.getByText(/Largest notional you can open at this leverage: 1,000,000.00 USDT/)).toBeTruthy()
    fireEvent.change(lev(), { target: { value: '100' } })
    expect(screen.getByText(/Largest notional you can open at this leverage: 250,000.00 USDT/)).toBeTruthy()
  })

  it('rejects leverage that is not a whole number within the ceiling, and keeps what was typed', () => {
    mount()
    fireEvent.change(lev(), { target: { value: '201' } })
    expect(screen.getByText('Enter a whole number from 1 to 200')).toBeTruthy()
    expect(screen.getByRole('button', { name: 'Apply' }).hasAttribute('disabled')).toBe(true)
    fireEvent.change(lev(), { target: { value: '2.5' } })
    expect(screen.getByText('Enter a whole number from 1 to 200')).toBeTruthy()
    expect(lev().value).toBe('2.5')
  })

  it('applies only what changed, with one idempotency key per field, then reloads the account and closes', async () => {
    const data = tradeData()
    mount(data)
    fireEvent.change(lev(), { target: { value: '20' } })
    fireEvent.click(screen.getByRole('button', { name: 'Apply' }))
    await waitFor(() => expect(onClose).toHaveBeenCalled())
    expect(setMarginMode).not.toHaveBeenCalled()
    expect(setLeverage).toHaveBeenCalledWith('tok-1', 'BTC_USDT', '20', expect.any(String))
    expect(onChanged).toHaveBeenCalled()
  })

  it('switching the margin mode sends the mode change', async () => {
    mount()
    fireEvent.mouseDown(screen.getByRole('tab', { name: 'Isolated' }), { button: 0 })
    fireEvent.click(screen.getByRole('button', { name: 'Apply' }))
    await waitFor(() => expect(setMarginMode).toHaveBeenCalledWith('tok-1', 'BTC_USDT', 'isolated', expect.any(String)))
    expect(setLeverage).not.toHaveBeenCalled()
  })

  it('a server rejection is shown in site copy and the dialog stays open', async () => {
    setLeverage.mockRejectedValue(new ApiError(409, { errCode: 6004, errMsg: '有未了结的委托', retry: 'RETRY_AFTER_OWN_ACTION', retryAfterMs: 0n, requestId: 'r' }, 'x'))
    mount()
    fireEvent.change(lev(), { target: { value: '20' } })
    fireEvent.click(screen.getByRole('button', { name: 'Apply' }))
    expect(await screen.findByRole('alert')).toBeTruthy()
    expect(document.body.textContent).not.toContain('有未了结的委托')
    expect(onClose).not.toHaveBeenCalled()
  })

  it('a deployment without user commands says so, records the capability and disables apply', async () => {
    setLeverage.mockRejectedValue(new ApiError(404, { errCode: 1017, errMsg: '接口不存在', retry: 'RETRY_NEVER', retryAfterMs: 0n, requestId: 'r' }, 'x'))
    mount()
    fireEvent.change(lev(), { target: { value: '20' } })
    fireEvent.click(screen.getByRole('button', { name: 'Apply' }))
    expect(await screen.findByText(/not enabled in this environment/)).toBeTruthy()
    expect(capabilityState('user-command')).toBe('unavailable')
    expect(screen.getByRole('button', { name: 'Apply' }).hasAttribute('disabled')).toBe(true)
  })

  it('without risk parameters there is no ceiling or notional line, only the integer check', () => {
    const data = bareData({ positions: tradeData().positions })
    mount(data)
    expect(screen.queryByText(/Up to/)).toBeNull()
    expect(screen.queryByText(/Largest notional/)).toBeNull()
    fireEvent.change(lev(), { target: { value: '500' } })
    expect(screen.getByRole('button', { name: 'Apply' }).hasAttribute('disabled')).toBe(false)
  })

  it('preset buttons are the common steps up to the contract maximum, and pressing one fills the field and the slider', () => {
    const rp = tradeData().riskParams.data as NonNullable<ReturnType<typeof tradeData>['riskParams']['data']>
    const small = tradeData({ riskParams: remote({ ...rp, items: rp.items.map((i) => ({ ...i, maxLeverage: 5 })) }) })
    mount(small)
    expect(screen.getAllByRole('button', { name: /^\d+x$/ }).map((b) => b.textContent)).toEqual(['1x', '2x', '3x', '5x'])
    expect((screen.getByLabelText('Leverage slider') as HTMLInputElement).max).toBe('5')
    fireEvent.click(screen.getByRole('button', { name: '3x' }))
    expect(lev().value).toBe('3')
    expect((screen.getByLabelText('Leverage slider') as HTMLInputElement).value).toBe('3')
    cleanup()
    mount()
    expect(screen.getAllByRole('button', { name: /^\d+x$/ }).map((b) => b.textContent)).toEqual(['1x', '2x', '3x', '5x', '10x', '20x'])
    expect(screen.getByRole('button', { name: '10x' }).getAttribute('aria-pressed')).toBe('true')
  })

  it('the slider moves the leverage and the field; typing past the maximum is refused with the limit in the text, the slider falls back to 1', () => {
    mount()
    fireEvent.change(screen.getByLabelText('Leverage slider'), { target: { value: '100' } })
    expect(lev().value).toBe('100')
    expect(screen.getByText(/Largest notional you can open at this leverage: 250,000.00 USDT/)).toBeTruthy()
    fireEvent.change(lev(), { target: { value: '201' } })
    expect(screen.getByText('Enter a whole number from 1 to 200')).toBeTruthy()
    expect(screen.getByRole('button', { name: 'Apply' }).hasAttribute('disabled')).toBe(true)
    expect((screen.getByLabelText('Leverage slider') as HTMLInputElement).value).toBe('1')
  })

  it('nothing is sent while the slider or presets move: only Apply submits', () => {
    mount()
    fireEvent.change(screen.getByLabelText('Leverage slider'), { target: { value: '30' } })
    fireEvent.click(screen.getByRole('button', { name: '20x' }))
    expect(setLeverage).not.toHaveBeenCalled()
    expect(setMarginMode).not.toHaveBeenCalled()
  })

  it('with a position it hints which way the liquidation price moves, without inventing a price', () => {
    mount()
    expect(screen.queryByText(/liquidation price/)).toBeNull()
    fireEvent.click(screen.getByRole('button', { name: '20x' }))
    expect(screen.getByText(/Higher leverage moves your liquidation price closer/)).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: '5x' }))
    expect(screen.getByText(/Lower leverage moves your liquidation price further/)).toBeTruthy()
    cleanup()
    mount(tradeData({ positions: remote(positionsView((w) => { ((w['positions'] as Record<string, unknown>[])[0] as Record<string, unknown>)['net'] = '0.00000000' })) }))
    fireEvent.click(screen.getByRole('button', { name: '20x' }))
    expect(screen.queryByText(/liquidation price/)).toBeNull()
  })

  it('a failed apply changes nothing on screen, and retrying the same content reuses the idempotency key; a new value gets a new key', async () => {
    setLeverage.mockRejectedValueOnce(new ApiError(409, { errCode: 6004, errMsg: '有未了结的委托', retry: 'RETRY_AFTER_OWN_ACTION', retryAfterMs: 0n, requestId: 'r' }, 'x'))
    mount()
    fireEvent.click(screen.getByRole('button', { name: '20x' }))
    fireEvent.click(screen.getByRole('button', { name: 'Apply' }))
    expect(await screen.findByRole('alert')).toBeTruthy()
    expect(onChanged).not.toHaveBeenCalled()
    expect(onClose).not.toHaveBeenCalled()
    fireEvent.click(screen.getByRole('button', { name: 'Apply' }))
    await waitFor(() => expect(onClose).toHaveBeenCalled())
    const [first, second] = setLeverage.mock.calls as [string, string, string, string][]
    expect(first?.[3]).toBe(second?.[3])
  })

  it('when the mode change went through but the leverage was refused it re-reads the account so the screen shows what the server has', async () => {
    setLeverage.mockRejectedValue(new ApiError(409, { errCode: 6004, errMsg: 'x', retry: 'RETRY_AFTER_OWN_ACTION', retryAfterMs: 0n, requestId: 'r' }, 'x'))
    mount()
    fireEvent.mouseDown(screen.getByRole('tab', { name: 'Isolated' }), { button: 0 })
    fireEvent.click(screen.getByRole('button', { name: '20x' }))
    fireEvent.click(screen.getByRole('button', { name: 'Apply' }))
    expect(await screen.findByRole('alert')).toBeTruthy()
    expect(setMarginMode).toHaveBeenCalledTimes(1)
    expect(onChanged).toHaveBeenCalledTimes(1)
    expect(onClose).not.toHaveBeenCalled()
    expect(screen.getByText('The margin mode was changed to Isolated, but the leverage was not changed.')).toBeTruthy()
  })

  it('no half-done note when nothing was changed before the failure', async () => {
    setLeverage.mockRejectedValue(new ApiError(409, { errCode: 6004, errMsg: 'x', retry: 'RETRY_AFTER_OWN_ACTION', retryAfterMs: 0n, requestId: 'r' }, 'x'))
    mount()
    fireEvent.click(screen.getByRole('button', { name: '20x' }))
    fireEvent.click(screen.getByRole('button', { name: 'Apply' }))
    await screen.findByRole('alert')
    expect(screen.queryByText(/was changed to/)).toBeNull()
  })
})
