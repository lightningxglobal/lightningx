// @vitest-environment jsdom
// 划转窗口里的今日划入额度与「确认中」的划入结果：组件级规格（api 层以模块替身）。
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { Dec } from '../../api/accountRead'
import { ApiError } from '../../api/client'
import { transferQuotaFromWire, transferStatusFromWire, type TransferQuota, type TransferStatus } from '../../api/quota'
import { capabilityState, resetCapabilitiesForTest } from '../../shared/errors/capability'
import { resetIntentKeysForTest } from '../../shared/hooks/intentKey'
import { ToastProvider } from '../../shared/ui'
import { TransferDialog } from './TransferDialog'
import { exceeds, TransferQuotaBlock } from './TransferQuotaBlock'
import { TransferStatusPanel } from './TransferStatusPanel'

const getTransferQuota = vi.fn()
const getTransferStatus = vi.fn()
const transfer = vi.fn()
vi.mock('../../api/quota', async (orig) => ({
  ...(await orig<typeof import('../../api/quota')>()),
  getTransferQuota: (...a: unknown[]) => getTransferQuota(...a) as unknown,
  getTransferStatus: (...a: unknown[]) => getTransferStatus(...a) as unknown,
}))
vi.mock('../../api/transfer', () => ({ transfer: (...a: unknown[]) => transfer(...a) as unknown }))
vi.mock('../../app/session/SessionProvider', () => ({ useSession: () => ({ authLost: vi.fn() }) }))

const err = (code: number, status = 503, retryAfterMs = 0n) => new ApiError(status, { errCode: code, errMsg: '服务端原文', retry: 'RETRY_BACKOFF', retryAfterMs, requestId: 'r' }, 'x')
const quotaOf = (patch: Record<string, unknown> = {}): TransferQuota => transferQuotaFromWire({ account: '1', asset: 'USDT', status: 'capped', limit: '1000.000000', used: '60.500000', remaining: '939.500000', reset_at: '2026-11-19T00:00:00.000000000Z', as_of_seq: '412807', ...patch })
const statusOf = (s: string, patch: Record<string, unknown> = {}): TransferStatus => transferStatusFromWire({ status: s, request_id: 'k-1', valid_until: new Date(Date.now() + 600_000).toISOString().replace(/\.\d{3}Z$/, 'Z'), status_url: '/api/v1/transfer/status?request_id=k-1', ...(s === 'pending' ? { poll_after_ms: 2000 } : {}), ...patch })
const dec = (value: bigint, scale = 6): Dec => ({ value, scale })

beforeEach(() => {
  getTransferQuota.mockReset().mockResolvedValue(quotaOf())
  getTransferStatus.mockReset()
  transfer.mockReset()
  resetCapabilitiesForTest()
  resetIntentKeysForTest()
})
afterEach(() => { cleanup(); vi.useRealTimers() })

const wrap = (ui: React.ReactElement) => render(<ToastProvider>{ui}</ToastProvider>)

describe('exceeds', () => {
  it('compares fixed-point values of different scales exactly', () => {
    expect(exceeds(dec(1000001n), dec(1000000n))).toBe(true)
    expect(exceeds(dec(1000000n), dec(1000000n))).toBe(false)
    expect(exceeds(dec(100n, 2), dec(1000000n, 6))).toBe(false) // 1.00 vs 1.000000
    expect(exceeds(dec(101n, 2), dec(1000000n, 6))).toBe(true)
    expect(exceeds(dec(9007199254740993n, 0), dec(9007199254740992n, 0))).toBe(true)
  })
})

describe('TransferQuotaBlock', () => {
  it('capped: what is left of the daily limit, the limit and the use, the reset time, and the note that it does not guarantee acceptance', async () => {
    wrap(<TransferQuotaBlock token="t" asset="USDT" entering={null} refresh={0} />)
    expect(await screen.findByText('Left of today’s limit: 939.500000 of 1,000.000000 USDT (used 60.500000)')).toBeTruthy()
    expect(screen.getByText(/The daily count resets at/)).toBeTruthy()
    expect(screen.getByText(/a transfer can still be refused for other reasons/)).toBeTruthy()
    expect(getTransferQuota).toHaveBeenCalledWith('t', 'USDT')
  })

  it('warns, without blocking, when the amount being entered is above what is left; and when the limit is used up', async () => {
    wrap(<TransferQuotaBlock token="t" asset="USDT" entering={dec(939500001n)} refresh={0} />)
    expect(await screen.findByText(/more than what is left of today’s limit, so it will be refused/)).toBeTruthy()
    cleanup()
    getTransferQuota.mockResolvedValue(quotaOf({ used: '1000.000000', remaining: '0.000000' }))
    wrap(<TransferQuotaBlock token="t" asset="USDT" entering={null} refresh={0} />)
    expect(await screen.findByText(/limit for transfers in is used up/)).toBeTruthy()
  })

  it('no warning when the amount fits exactly', async () => {
    wrap(<TransferQuotaBlock token="t" asset="USDT" entering={dec(939500000n)} refresh={0} />)
    await screen.findByText(/Left of today/)
    expect(screen.queryByText(/so it will be refused/)).toBeNull()
  })

  it('not_configured says transfers in are refused; uncapped says there is no daily limit', async () => {
    getTransferQuota.mockResolvedValue(transferQuotaFromWire({ account: '1', asset: 'DOGE', status: 'not_configured', remaining: '0.0000', reset_at: '2026-11-19T00:00:00Z', as_of_seq: '1' }))
    wrap(<TransferQuotaBlock token="t" asset="DOGE" entering={null} refresh={0} />)
    expect(await screen.findByText('No daily limit is configured for DOGE, so transfers in are refused.')).toBeTruthy()
    cleanup()
    getTransferQuota.mockResolvedValue(transferQuotaFromWire({ account: '1', asset: 'USDT', status: 'uncapped', reset_at: '2026-11-19T00:00:00Z', as_of_seq: '1' }))
    wrap(<TransferQuotaBlock token="t" asset="USDT" entering={null} refresh={0} />)
    expect(await screen.findByText('No daily limit applies to USDT in this environment.')).toBeTruthy()
  })

  it('a failed read is "could not read", with a manual retry that reads once more — never zero, never "no limit"', async () => {
    getTransferQuota.mockRejectedValueOnce(err(9001))
    wrap(<TransferQuotaBlock token="t" asset="USDT" entering={null} refresh={0} />)
    expect(await screen.findByText('Could not read today’s transfer limit.')).toBeTruthy()
    expect(screen.queryByText(/Left of today/)).toBeNull()
    expect(screen.queryByText(/No daily limit/)).toBeNull()
    expect(getTransferQuota).toHaveBeenCalledTimes(1) // 不自动重发
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }))
    expect(await screen.findByText(/Left of today/)).toBeTruthy()
    expect(getTransferQuota).toHaveBeenCalledTimes(2)
  })

  it('a deployment without the read falls back to the general note and records the capability', async () => {
    getTransferQuota.mockRejectedValue(new ApiError(404, { errCode: 1017, errMsg: 'x', retry: 'RETRY_NEVER', retryAfterMs: 0n, requestId: 'r' }, 'x'))
    wrap(<TransferQuotaBlock token="t" asset="USDT" entering={null} refresh={0} />)
    expect(await screen.findByText(/per-transfer limit and a daily total limit/)).toBeTruthy()
    expect(capabilityState('transfer-quota')).toBe('unavailable')
  })

  it('reads again after a transfer went through (refresh counter), and again when the asset changes', async () => {
    const { rerender } = wrap(<TransferQuotaBlock token="t" asset="USDT" entering={null} refresh={0} />)
    await screen.findByText(/Left of today/)
    rerender(<ToastProvider><TransferQuotaBlock token="t" asset="USDT" entering={null} refresh={1} /></ToastProvider>)
    await waitFor(() => expect(getTransferQuota).toHaveBeenCalledTimes(2))
    rerender(<ToastProvider><TransferQuotaBlock token="t" asset="ETH" entering={null} refresh={1} /></ToastProvider>)
    await waitFor(() => expect(getTransferQuota).toHaveBeenLastCalledWith('t', 'ETH'))
  })
})

describe('TransferStatusPanel', () => {
  const mount = (initial: TransferStatus) => {
    const onFinal = vi.fn()
    const onRetry = vi.fn()
    wrap(<TransferStatusPanel token="t" initial={initial} onFinal={onFinal} onRetry={onRetry} />)
    return { onFinal, onRetry }
  }

  it('pending is "being confirmed, not a failure"; it reads the status after the suggested interval, then settles', async () => {
    vi.useFakeTimers()
    getTransferStatus.mockResolvedValue(statusOf('completed'))
    const { onFinal } = mount(statusOf('pending'))
    expect(screen.getByText('Pending')).toBeTruthy()
    expect(screen.getByText(/This is not a failure: do not submit it again/)).toBeTruthy()
    expect(getTransferStatus).not.toHaveBeenCalled()
    await act(async () => { await vi.advanceTimersByTimeAsync(1900) })
    expect(getTransferStatus).not.toHaveBeenCalled()
    await act(async () => { await vi.advanceTimersByTimeAsync(200) })
    expect(getTransferStatus).toHaveBeenCalledWith('t', 'k-1')
    expect(screen.getByText('Completed')).toBeTruthy()
    expect(onFinal).toHaveBeenCalledTimes(1)
    await act(async () => { await vi.advanceTimersByTimeAsync(60_000) })
    expect(getTransferStatus).toHaveBeenCalledTimes(1) // 终态之后不再读
  })

  it('keeps asking at the suggested interval while it stays pending (and never faster than the floor)', async () => {
    vi.useFakeTimers()
    getTransferStatus.mockResolvedValue(statusOf('pending', { poll_after_ms: 0 }))
    mount(statusOf('pending', { poll_after_ms: 0 }))
    await act(async () => { await vi.advanceTimersByTimeAsync(499) })
    expect(getTransferStatus).not.toHaveBeenCalled()
    // React 的 act 在退出时才把状态更新落到界面、重排下一次读：一步一步推进，每步一个 act
    for (let i = 0; i < 6; i++) await act(async () => { await vi.advanceTimersByTimeAsync(501) })
    expect(getTransferStatus.mock.calls.length).toBeGreaterThanOrEqual(5) // 每 500 毫秒一次（下限），不会更快
    expect(getTransferStatus.mock.calls.length).toBeLessThanOrEqual(7)
  })

  it('a failed read does not mean the transfer failed: it says so, shows site copy, and keeps trying', async () => {
    vi.useFakeTimers()
    getTransferStatus.mockRejectedValueOnce(err(9003, 503, 1000n)).mockResolvedValue(statusOf('completed'))
    const { onFinal } = mount(statusOf('pending'))
    await act(async () => { await vi.advanceTimersByTimeAsync(2100) })
    expect(screen.getByText(/does not mean the transfer failed/)).toBeTruthy()
    expect(document.body.textContent).not.toContain('服务端原文')
    expect(screen.getByText('Pending')).toBeTruthy()
    await act(async () => { await vi.advanceTimersByTimeAsync(1100) }) // 按信封里的 retry_after_ms 退避
    expect(onFinal).toHaveBeenCalledTimes(1)
  })

  it('not_executed: nothing moved, the reason in site copy, and a way to start a new transfer', async () => {
    vi.useFakeTimers()
    getTransferStatus.mockResolvedValue(statusOf('not_executed', { err_code: 3001, err_msg: '服务端原文' }))
    const { onRetry } = mount(statusOf('pending'))
    await act(async () => { await vi.advanceTimersByTimeAsync(2100) })
    expect(screen.getByText('Not carried out')).toBeTruthy()
    expect(screen.getByText(/There is not enough margin or balance for this/)).toBeTruthy()
    expect(document.body.textContent).not.toContain('服务端原文')
    fireEvent.click(screen.getByRole('button', { name: 'Start a new transfer' }))
    expect(onRetry).toHaveBeenCalledTimes(1)
  })

  it('withdrawn and closed are terminal, neutral, and also offer a new transfer; completed does not', () => {
    mount(statusOf('withdrawn'))
    expect(screen.getByText('The transfer was withdrawn and no funds moved.')).toBeTruthy()
    expect(screen.getByRole('button', { name: 'Start a new transfer' })).toBeTruthy()
    cleanup()
    mount(statusOf('closed'))
    expect(screen.getByText(/it was confirmed not carried out/)).toBeTruthy()
    cleanup()
    mount(statusOf('completed'))
    expect(screen.queryByRole('button', { name: 'Start a new transfer' })).toBeNull()
    expect(getTransferStatus).not.toHaveBeenCalled()
  })

  it('an initial "completed" (200) tells the page right away', () => {
    const { onFinal } = mount(statusOf('completed'))
    expect(onFinal).toHaveBeenCalledTimes(1)
  })

  it('a number nobody accepted (404/1017) is "not found, nothing moved" and stops polling', async () => {
    vi.useFakeTimers()
    getTransferStatus.mockRejectedValue(new ApiError(404, { errCode: 1017, errMsg: 'x', retry: 'RETRY_NEVER', retryAfterMs: 0n, requestId: 'r' }, 'x'))
    mount(statusOf('pending'))
    await act(async () => { await vi.advanceTimersByTimeAsync(2100) })
    expect(screen.getByText('Not found')).toBeTruthy()
    await act(async () => { await vi.advanceTimersByTimeAsync(60_000) })
    expect(getTransferStatus).toHaveBeenCalledTimes(1)
  })

  it('past the validity period with no result it stops asking by itself and says the result is unknown; "Check now" asks again', async () => {
    vi.useFakeTimers()
    getTransferStatus.mockResolvedValue(statusOf('pending'))
    mount(statusOf('pending', { valid_until: new Date(Date.now() - 120_000).toISOString().replace(/\.\d{3}Z$/, 'Z') }))
    await act(async () => { await vi.advanceTimersByTimeAsync(2100) })
    expect(screen.getByText(/still unknown after the request’s validity period/)).toBeTruthy()
    expect(getTransferStatus).not.toHaveBeenCalled()
    await act(async () => { await vi.advanceTimersByTimeAsync(30_000) })
    expect(getTransferStatus).not.toHaveBeenCalled()
    getTransferStatus.mockResolvedValue(statusOf('completed'))
    await act(async () => { fireEvent.click(screen.getByRole('button', { name: 'Check now' })) })
    expect(screen.getByText('Completed')).toBeTruthy()
  })

  it('stops reading when it goes away (the dialog was closed)', async () => {
    vi.useFakeTimers()
    getTransferStatus.mockResolvedValue(statusOf('pending'))
    mount(statusOf('pending'))
    cleanup()
    await act(async () => { await vi.advanceTimersByTimeAsync(60_000) })
    expect(getTransferStatus).not.toHaveBeenCalled()
  })
})

describe('TransferDialog', () => {
  const assets = [{ asset: 'USDT', fundingAvailable: dec(18420500000n), tradingFree: dec(5000000000n) }, { asset: 'ETH', fundingAvailable: dec(600000000n), tradingFree: dec(600000000n) }]
  const mount = (o: { token?: string; initialAsset?: string } = {}) => {
    const onDone = vi.fn()
    const onOpenChange = vi.fn()
    wrap(<TransferDialog open onOpenChange={onOpenChange} assets={assets} initialAsset={o.initialAsset ?? 'USDT'} token={o.token ?? 't'} onDone={onDone} />)
    return { onDone, onOpenChange }
  }
  const fill = (v: string) => fireEvent.change(screen.getByLabelText('Amount'), { target: { value: v } })

  it('shows today’s remaining limit for moves into trading and warns about an amount above it; not for moves out', async () => {
    mount()
    expect(await screen.findByText(/Left of today’s limit: 939.500000 of 1,000.000000 USDT/)).toBeTruthy()
    fill('939.500001')
    expect(await screen.findByText(/it will be refused/)).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: 'Swap direction' }))
    expect(screen.queryByTestId('transfer-quota')).toBeNull()
  })

  it('a 202 pending answer keeps the dialog open on the status, with no form to submit again; completion tells the page and re-reads the quota', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    transfer.mockResolvedValue({ duplicate: false, acctSeq: null, status: statusOf('pending') })
    getTransferStatus.mockResolvedValue(statusOf('completed'))
    const { onDone, onOpenChange } = mount()
    await screen.findByText(/Left of today/)
    fill('100')
    fireEvent.click(screen.getByRole('button', { name: 'Confirm transfer' }))
    expect(await screen.findByTestId('transfer-status')).toBeTruthy()
    expect(screen.queryByRole('button', { name: 'Confirm transfer' })).toBeNull()
    expect(onOpenChange).not.toHaveBeenCalledWith(false)
    expect(transfer).toHaveBeenCalledTimes(1)
    const key = transfer.mock.calls[0]?.[4] as string
    await act(async () => { await vi.advanceTimersByTimeAsync(2100) })
    expect(getTransferStatus).toHaveBeenCalledWith('t', 'k-1')
    expect(onDone).toHaveBeenCalledWith(null)
    expect(key.length).toBeGreaterThan(0)
  })

  it('"Start a new transfer" after a not-carried-out result brings the form back with a fresh key', async () => {
    transfer.mockResolvedValue({ duplicate: false, acctSeq: null, status: statusOf('not_executed', { err_code: 3001 }) })
    mount()
    await screen.findByText(/Left of today/)
    fill('100')
    fireEvent.click(screen.getByRole('button', { name: 'Confirm transfer' }))
    fireEvent.click(await screen.findByRole('button', { name: 'Start a new transfer' }))
    fill('100')
    fireEvent.click(screen.getByRole('button', { name: 'Confirm transfer' }))
    await waitFor(() => expect(transfer).toHaveBeenCalledTimes(2))
    expect(transfer.mock.calls[1]?.[4]).not.toBe(transfer.mock.calls[0]?.[4])
  })

  it('a 200 completed TransferStatus is a finished transfer: toast, page told, dialog closes', async () => {
    transfer.mockResolvedValue({ duplicate: false, acctSeq: null, status: statusOf('completed') })
    const { onDone, onOpenChange } = mount()
    await screen.findByText(/Left of today/)
    fill('100')
    fireEvent.click(screen.getByRole('button', { name: 'Confirm transfer' }))
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false))
    expect(onDone).toHaveBeenCalledWith(null)
  })

  it('the classic answer (acct_seq) still closes the dialog with the read-after-write mark', async () => {
    transfer.mockResolvedValue({ duplicate: false, acctSeq: 12n, status: null })
    const { onDone, onOpenChange } = mount()
    await screen.findByText(/Left of today/)
    fill('100')
    fireEvent.click(screen.getByRole('button', { name: 'Confirm transfer' }))
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false))
    expect(onDone).toHaveBeenCalledWith(12n)
  })

  describe('the idempotency key outlives the dialog', () => {
    const open = () => {
      const m = mount()
      return m
    }
    const send = async (v: string, n: number) => {
      await screen.findByText(/Left of today/)
      fill(v)
      fireEvent.click(screen.getByRole('button', { name: 'Confirm transfer' }))
      await waitFor(() => expect(transfer).toHaveBeenCalledTimes(n))
    }
    const keys = () => transfer.mock.calls.map((c) => c[4] as string)
    const unmount = () => cleanup()

    it('after an uncertain result (9003, or no envelope) a reopened dialog with the same amount sends the SAME key', async () => {
      transfer.mockRejectedValueOnce(err(9003)).mockRejectedValueOnce(new ApiError(0, null, 'network down', 'network')).mockResolvedValue({ duplicate: true, acctSeq: 1n, status: null })
      open()
      await send('100', 1)
      await screen.findByRole('alert')
      unmount()
      open()
      await send('100', 2)
      unmount()
      open()
      await send('100', 3)
      expect(new Set(keys()).size).toBe(1)
    })

    it('after a definite refusal, or after a success, the next time is a NEW key; a different amount or direction is a different intent', async () => {
      transfer.mockRejectedValueOnce(err(3001, 422)).mockResolvedValue({ duplicate: false, acctSeq: 5n, status: null })
      open()
      await send('100', 1)
      await screen.findByRole('alert')
      unmount()
      open()
      await send('100', 2) // 成功
      unmount()
      open()
      await send('100', 3)
      expect(keys()[1]).not.toBe(keys()[0])
      expect(keys()[2]).not.toBe(keys()[1])
      transfer.mockRejectedValue(err(9003))
      unmount()
      open()
      await send('7', 4)
      unmount()
      open()
      await send('8', 5)
      expect(keys()[4]).not.toBe(keys()[3])
    })

    it('an accepted-but-pending transfer keeps its key after the dialog is closed: reopening with the same amount asks for the same record; a new transfer after "not carried out" gets a new key', async () => {
      transfer.mockResolvedValue({ duplicate: false, acctSeq: null, status: statusOf('pending') })
      open()
      await send('100', 1)
      await screen.findByTestId('transfer-status')
      unmount() // 关窗，结果还没读到
      open()
      await send('100', 2)
      expect(keys()[1]).toBe(keys()[0])
      cleanup()
      // 终态是「未执行」：重新发起要新单号
      resetIntentKeysForTest()
      transfer.mockReset().mockResolvedValue({ duplicate: false, acctSeq: null, status: statusOf('not_executed', { err_code: 3001 }) })
      open()
      await send('100', 1)
      fireEvent.click(await screen.findByRole('button', { name: 'Start a new transfer' }))
      fill('100')
      fireEvent.click(screen.getByRole('button', { name: 'Confirm transfer' }))
      await waitFor(() => expect(transfer).toHaveBeenCalledTimes(2))
      expect(keys()[1]).not.toBe(keys()[0])
    })

    // 意图的每个字段各一条：9003 之后只换这一个字段，发出的键必须不同（去掉任何一个字段就会变红）
    const firstAndSecond = async (second: (m: ReturnType<typeof mount>) => Promise<void> | void, opts: { token?: string; initialAsset?: string } = {}, firstAmount = '100') => {
      transfer.mockRejectedValue(err(9003))
      open()
      await send(firstAmount, 1)
      unmount()
      const m = mount(opts)
      await second(m)
      await waitFor(() => expect(transfer).toHaveBeenCalledTimes(2))
      return keys()
    }
    it('the account (token) is part of the intent', async () => {
      const k = await firstAndSecond(async () => { await screen.findByText(/Left of today/); fill('100'); fireEvent.click(screen.getByRole('button', { name: 'Confirm transfer' })) }, { token: 'other-token' })
      expect(k[1]).not.toBe(k[0])
      expect(transfer.mock.calls[1]?.[0]).toBe('other-token')
    })
    it('the asset is part of the intent', async () => {
      const k = await firstAndSecond(async () => { await screen.findByText(/Left of today/); fill('1'); fireEvent.click(screen.getByRole('button', { name: 'Confirm transfer' })) }, { initialAsset: 'ETH' }, '1') // 金额与位数都相同（都是 1.000000）：只有资产不同
      expect(transfer.mock.calls[1]?.[2]).toBe('ETH')
      expect(k[1]).not.toBe(k[0])
    })
    it('the direction is part of the intent', async () => {
      const k = await firstAndSecond(() => {
        fireEvent.click(screen.getByRole('button', { name: 'Swap direction' }))
        fill('100')
        fireEvent.click(screen.getByRole('button', { name: 'Confirm transfer' }))
      })
      expect(transfer.mock.calls[1]?.[1]).toBe('out')
      expect(k[1]).not.toBe(k[0])
    })
    it('control: with nothing changed the key is the same (so the three tests above isolate one field each)', async () => {
      const k = await firstAndSecond(async () => { await screen.findByText(/Left of today/); fill('100'); fireEvent.click(screen.getByRole('button', { name: 'Confirm transfer' })) })
      expect(k[1]).toBe(k[0])
    })

    it('a pending transfer that is read as completed settles its key: the same amount again is a NEW transfer, not a replay', async () => {
      vi.useFakeTimers({ shouldAdvanceTime: true })
      transfer.mockResolvedValue({ duplicate: false, acctSeq: null, status: statusOf('pending') })
      getTransferStatus.mockResolvedValue(statusOf('completed'))
      const { onDone } = open()
      await send('100', 1)
      await screen.findByTestId('transfer-status')
      await act(async () => { await vi.advanceTimersByTimeAsync(2100) })
      await waitFor(() => expect(onDone).toHaveBeenCalledWith(null)) // 读到 completed
      unmount()
      open()
      await send('100', 2)
      expect(keys()[1]).not.toBe(keys()[0])
    })
  })
})
