// @vitest-environment jsdom
import { cleanup, fireEvent, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError } from '../../api/client'
import type { SymbolInfo } from '../../api/types'
import { resetIntentKeysForTest } from '../../shared/hooks/intentKey'
import { capabilityState, resetCapabilitiesForTest } from '../../shared/errors/capability'
import { IsolatedMarginDialog } from './IsolatedMarginDialog'
import { sym as symbolOf } from '../../test/fixtures'
import { BTC, balanceView, positionsView, remote, renderTrade, tradeData } from './fixtures/tradeFixtures'
import { useSymbolAccount } from './symbolContext'
import { useTradeData } from './tradeData'

const adjust = vi.fn()
vi.mock('../../api/trading', () => ({
  adjustIsolatedMargin: (...a: unknown[]) => adjust(...a) as unknown,
  placeOrder: vi.fn(), setLeverage: vi.fn(), setMarginMode: vi.fn(), cancelOrder: vi.fn(), cancelAllOrders: vi.fn(),
}))

const err = (code: number, status = 422, retry: 'RETRY_NEVER' | 'RETRY_BACKOFF' | 'RETRY_AFTER_OWN_ACTION' = 'RETRY_NEVER') =>
  new ApiError(status, { errCode: code, errMsg: '服务端原文', retry, retryAfterMs: 0n, requestId: 'r' }, 'x')

const onClose = vi.fn()
const onChanged = vi.fn()
// 仓位：BTC 逐仓，逐仓保证金 651.000000（6 位小数）
const isolated = (patch: (p: Record<string, unknown>) => void = () => undefined) => tradeData({
  positions: remote(positionsView((w) => { const p = (w['positions'] as Record<string, unknown>[])[0] as Record<string, unknown>; p['mode'] = 'isolated'; p['isolated_margin'] = '651.000000'; patch(p) })),
})

function Harness({ liquidating = false, token = 'tok-1', sym = BTC }: { liquidating?: boolean; token?: string; sym?: SymbolInfo }) {
  const acct = useSymbolAccount(sym)
  const d = useTradeData()
  const position = d.positions.data?.positions[0]
  if (position === undefined) return null
  return <IsolatedMarginDialog sym={sym} position={position} acct={acct} liquidating={liquidating} token={token} onClose={onClose} onChanged={onChanged} />
}
const mount = (data = isolated(), liquidating = false, who: { token?: string; sym?: SymbolInfo } = {}) => renderTrade(<Harness liquidating={liquidating} {...who} />, data)
const amount = () => screen.getByLabelText('Amount (USDT)') as HTMLInputElement
const type = (v: string) => fireEvent.change(amount(), { target: { value: v } })
const apply = () => screen.getByRole('button', { name: 'Apply' })
const removeTab = () => fireEvent.mouseDown(screen.getByRole('tab', { name: 'Remove' }), { button: 0 })

beforeEach(() => { adjust.mockReset().mockResolvedValue({ duplicate: false, acctSeq: 9n }); onClose.mockReset(); onChanged.mockReset(); resetCapabilitiesForTest(); resetIntentKeysForTest() })
afterEach(cleanup)

describe('IsolatedMarginDialog', () => {
  it('a replayed command (duplicate: true) is said to have been carried out earlier, not reported as just applied', async () => {
    adjust.mockResolvedValue({ duplicate: true, acctSeq: 9n })
    mount()
    type('5')
    fireEvent.click(apply())
    await waitFor(() => expect(onClose).toHaveBeenCalled())
    expect(onChanged).toHaveBeenCalledTimes(1)
    expect((await screen.findAllByText('This request was already carried out earlier (a repeated request); it was not applied again.')).length).toBeGreaterThan(0)
    expect(screen.queryByText('Isolated margin updated')).toBeNull()
  })

  it('adding sends a positive decimal string at the asset precision, with a key; success reloads and closes', async () => {
    mount()
    type('5.25')
    fireEvent.click(apply())
    await waitFor(() => expect(onClose).toHaveBeenCalled())
    expect(adjust).toHaveBeenCalledWith('tok-1', 'BTC_USDT', '5.250000', expect.any(String))
    expect(onChanged).toHaveBeenCalledTimes(1)
    expect(await screen.findByText('Isolated margin updated')).toBeTruthy()
  })

  it('removing sends the same magnitude with a minus sign', async () => {
    mount()
    removeTab()
    type('100')
    fireEvent.click(apply())
    await waitFor(() => expect(adjust).toHaveBeenCalled())
    expect(adjust.mock.calls[0]?.slice(0, 3)).toEqual(['tok-1', 'BTC_USDT', '-100.000000'])
  })

  it('shows the current margin and the margin after the change, exactly, without going through number', () => {
    mount(isolated((p) => { p['isolated_margin'] = '9007199254740.993001' }))
    expect(screen.getByText(/Current isolated margin: 9,007,199,254,740.993001 USDT/)).toBeTruthy()
    type('0.000001')
    expect(screen.getByText('After: 9,007,199,254,740.993002 USDT')).toBeTruthy()
    removeTab()
    expect(screen.getByText('After: 9,007,199,254,740.993000 USDT')).toBeTruthy()
  })

  it('blocks input that is plainly wrong, next to the field, and sends nothing: format, decimals, zero, more than held', () => {
    mount()
    type('abc')
    expect(screen.getByText('Enter a positive decimal, e.g. 1.25')).toBeTruthy()
    type('1.0000001')
    expect(screen.getByText('At most 6 decimal places')).toBeTruthy()
    type('0')
    expect(screen.getByText('Amount must be greater than 0')).toBeTruthy()
    expect(apply().hasAttribute('disabled')).toBe(true)
    removeTab()
    type('651.000001')
    expect(screen.getByText('More than the isolated margin you hold')).toBeTruthy()
    type('651')
    expect(apply().hasAttribute('disabled')).toBe(false)
    expect(adjust).not.toHaveBeenCalled()
  })

  it('adding more than the available funds is a warning, not a block (the server decides)', async () => {
    mount()
    type('999999')
    expect(screen.getByText('More than your available funds; the server may refuse it.')).toBeTruthy()
    fireEvent.click(apply())
    await waitFor(() => expect(adjust).toHaveBeenCalledTimes(1))
  })

  it('while the account is being liquidated only adding is possible', () => {
    mount(isolated(), true)
    expect(screen.getByRole('tab', { name: 'Remove' }).hasAttribute('disabled')).toBe(true)
    expect(screen.getByText(/margin can only be added/)).toBeTruthy()
  })

  it('a refusal is shown in site copy (never the server text) and keeps the dialog open: 3001 differs for add and remove, 1001, 6007', async () => {
    adjust.mockRejectedValueOnce(err(3001))
    mount()
    type('5')
    fireEvent.click(apply())
    expect(await screen.findByText('Not enough available funds to add this much margin.')).toBeTruthy()
    expect(document.body.textContent).not.toContain('服务端原文')
    cleanup()
    adjust.mockRejectedValueOnce(err(3001))
    mount()
    removeTab()
    type('5')
    fireEvent.click(apply())
    expect(await screen.findByText(/leave too little margin to keep the position open/)).toBeTruthy()
    cleanup()
    adjust.mockRejectedValueOnce(err(1001))
    mount()
    type('5')
    fireEvent.click(apply())
    expect(await screen.findByText(/isolated mode with a position/)).toBeTruthy()
    cleanup()
    adjust.mockRejectedValueOnce(err(6007, 409))
    mount()
    type('5')
    fireEvent.click(apply())
    expect(await screen.findByText(/being liquidated; until that finishes/)).toBeTruthy()
    expect(onClose).not.toHaveBeenCalled()
  })

  it('an uncertain result (9003, 9001, no envelope) retries with the SAME idempotency key and says it will not run twice', async () => {
    adjust.mockRejectedValueOnce(err(9003, 503, 'RETRY_BACKOFF')).mockRejectedValueOnce(new ApiError(0, null, 'network down', 'network')).mockRejectedValueOnce(err(9001, 503, 'RETRY_BACKOFF'))
    mount()
    type('5')
    for (let i = 1; i <= 3; i++) {
      fireEvent.click(apply())
      await waitFor(() => expect(adjust).toHaveBeenCalledTimes(i))
      await screen.findByText(/The result is not certain/)
    }
    fireEvent.click(apply())
    await waitFor(() => expect(onClose).toHaveBeenCalled())
    const keys = adjust.mock.calls.map((c) => c[3] as string)
    expect(new Set(keys).size).toBe(1)
    expect(keys).toHaveLength(4)
  })

  it('a definite refusal means the next attempt is a new request with a new key; so does changing the content', async () => {
    adjust.mockRejectedValueOnce(err(3001))
    mount()
    type('5')
    fireEvent.click(apply())
    await screen.findByRole('alert')
    fireEvent.click(apply()) // 同样的内容，但上一次已经有了明确答复
    await waitFor(() => expect(adjust).toHaveBeenCalledTimes(2))
    expect(adjust.mock.calls[1]?.[3]).not.toBe(adjust.mock.calls[0]?.[3])
    cleanup()
    adjust.mockReset().mockRejectedValue(err(9003, 503, 'RETRY_BACKOFF'))
    mount()
    type('5')
    fireEvent.click(apply())
    await waitFor(() => expect(adjust).toHaveBeenCalledTimes(1))
    type('6') // 内容变了：同一个键配不同内容会被拒（6002）
    fireEvent.click(apply())
    await waitFor(() => expect(adjust).toHaveBeenCalledTimes(2))
    expect(adjust.mock.calls[1]?.[3]).not.toBe(adjust.mock.calls[0]?.[3])
  })

  it('a deployment without user commands (404/1017) says so, records the capability and disables apply', async () => {
    adjust.mockRejectedValue(err(1017, 404))
    mount()
    type('5')
    fireEvent.click(apply())
    expect(await screen.findByText(/not enabled in this environment/)).toBeTruthy()
    expect(capabilityState('user-command')).toBe('unavailable')
    expect(apply().hasAttribute('disabled')).toBe(true)
  })

  it('the click puts the button into its busy state at once and a second click sends nothing more', async () => {
    let release: () => void = () => undefined
    adjust.mockReturnValue(new Promise((r) => { release = () => r({ duplicate: false, acctSeq: 1n }) }))
    mount()
    type('5')
    fireEvent.click(apply())
    expect(apply().getAttribute('aria-busy')).toBe('true')
    fireEvent.click(apply())
    expect(adjust).toHaveBeenCalledTimes(1)
    release()
    await waitFor(() => expect(onClose).toHaveBeenCalled())
  })

  it('without a balance row the available line is simply absent (nothing invented)', () => {
    mount(tradeData({ ...isolated(), balance: remote(balanceView((w) => { w['risk'] = [] })) }))
    type('5')
    expect(screen.queryByText(/^Available:/)).toBeNull()
  })
})

describe('the idempotency key outlives the dialog (a command that may have gone through must not run twice)', () => {
  const submit = async (n: number) => {
    fireEvent.click(apply())
    await waitFor(() => expect(adjust).toHaveBeenCalledTimes(n))
  }
  const keys = () => adjust.mock.calls.map((c) => c[3] as string)

  it('after an uncertain result, closing and reopening the dialog and entering the same amount sends the SAME key', async () => {
    adjust.mockRejectedValueOnce(err(9003, 503, 'RETRY_BACKOFF'))
    const first = mount()
    type('5')
    await submit(1)
    await screen.findByText(/The result is not certain/)
    first.unmount() // 关窗
    mount() // 再开：新挂载的弹窗，什么状态都没有
    type('5')
    await submit(2)
    expect(keys()[1]).toBe(keys()[0])
    expect(keys()).toHaveLength(2)
  })

  it('the same holds when there was no envelope at all (network down), and when it is retried several times across dialogs', async () => {
    adjust.mockRejectedValueOnce(new ApiError(0, null, 'network down', 'network')).mockRejectedValueOnce(err(9001, 503, 'RETRY_BACKOFF'))
    for (let i = 1; i <= 3; i++) {
      const m = mount()
      type('5')
      await submit(i)
      m.unmount()
    }
    expect(new Set(keys()).size).toBe(1)
  })

  it('after a definite answer (refused) a reopened dialog sends a NEW key; so does a success followed by the same amount again', async () => {
    adjust.mockRejectedValueOnce(err(3001))
    const first = mount()
    type('5')
    await submit(1)
    await screen.findByRole('alert')
    first.unmount()
    mount()
    type('5')
    await submit(2)
    expect(keys()[1]).not.toBe(keys()[0])
    await waitFor(() => expect(onClose).toHaveBeenCalled()) // 第二次成功
    cleanup()
    mount()
    type('5')
    await submit(3)
    expect(keys()[2]).not.toBe(keys()[1])
  })

  it('a different amount is a different intent (new key); coming back to the unresolved amount gets its original key back', async () => {
    adjust.mockRejectedValue(err(9003, 503, 'RETRY_BACKOFF'))
    const a = mount()
    type('5')
    await submit(1)
    a.unmount()
    const b = mount()
    type('6')
    await submit(2)
    b.unmount()
    mount()
    type('5')
    await submit(3)
    expect(keys()[1]).not.toBe(keys()[0])
    expect(keys()[2]).toBe(keys()[0])
  })

  // 意图的每个字段各一条：9003 之后只换这一个字段，发出的键必须不同（去掉任何一个字段就会变红）
  const onlyThisChanges = async (second: { token?: string; sym?: SymbolInfo }) => {
    adjust.mockRejectedValue(err(9003, 503, 'RETRY_BACKOFF'))
    const a = mount()
    type('5')
    await submit(1)
    a.unmount()
    mount(isolated(), false, second)
    type('5')
    await submit(2)
    return keys()
  }
  it('the account (token) is part of the intent: another account never reuses the key', async () => {
    const k = await onlyThisChanges({ token: 'tok-2' })
    expect(k[1]).not.toBe(k[0])
    expect(adjust.mock.calls[1]?.[0]).toBe('tok-2')
  })
  it('the contract is part of the intent: another contract never reuses the key', async () => {
    const k = await onlyThisChanges({ sym: symbolOf('ETH_USDT') })
    expect(k[1]).not.toBe(k[0])
    expect(adjust.mock.calls[1]?.[1]).toBe('ETH_USDT')
  })
  it('control: with nothing changed the key is the same (so the two tests above really isolate one field)', async () => {
    const k = await onlyThisChanges({})
    expect(k[1]).toBe(k[0])
  })

  it('direction is part of the intent: adding 5 and removing 5 never share a key', async () => {
    adjust.mockRejectedValue(err(9003, 503, 'RETRY_BACKOFF'))
    const a = mount()
    type('5')
    await submit(1)
    a.unmount()
    mount()
    removeTab()
    type('5')
    await submit(2)
    expect(keys()[1]).not.toBe(keys()[0])
    expect(adjust.mock.calls[1]?.[2]).toBe('-5.000000')
  })
})
