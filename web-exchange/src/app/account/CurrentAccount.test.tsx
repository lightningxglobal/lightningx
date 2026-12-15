// @vitest-environment jsdom
// 「当前账户」的取值：交易账户列表可用时认列表，读不到（读失败、超时、不含它）时仍按所选编号，不退回成登录账户／主账户。
import { cleanup, render, screen } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import type { TradingAccountsApi } from '../../features/account/tradingAccounts'
import { CurrentAccountProvider, useCurrentAccount } from './CurrentAccount'

let ta: Pick<TradingAccountsApi, 'state' | 'list' | 'currentId' | 'switchTo'>
vi.mock('../session/SessionProvider', () => ({ useSession: () => ({ session: { token: 'tok', username: 'demo' } }) }))
vi.mock('../../features/account/tradingAccounts', () => ({
  TradingAccountsProvider: ({ children }: { children: React.ReactNode }) => <>{children}</>,
  useTradingAccounts: () => ta,
}))

function Probe() {
  const a = useCurrentAccount()
  return <p data-testid="p">{a === null ? 'none' : `${a.key}|${a.name ?? 'null'}|${a.token}`}</p>
}
const show = (v: typeof ta) => {
  ta = v
  render(<CurrentAccountProvider><Probe /></CurrentAccountProvider>)
  return screen.getByTestId('p').textContent
}
afterEach(cleanup)
const main = { id: '5', label: null, isMain: true, createdAtNs: null }
const swing = { id: '6', label: 'Swing', isMain: false, createdAtNs: null }
const noLabel = { id: '7', label: null, isMain: false, createdAtNs: null }
const base = { switchTo: async () => null }

describe('CurrentAccount value', () => {
  it('no trading-account list and nothing chosen: the login account, as before', () => {
    expect(show({ ...base, state: 'idle', list: [], currentId: null })).toBe('login|null|tok')
  })
  it('list available: the entry decides — main has no name, a sub-account its label, an unlabelled one its number', () => {
    expect(show({ ...base, state: 'available', list: [main, swing], currentId: '5' })).toBe('5|null|tok')
  })
  it('list available, a labelled sub-account', () => {
    expect(show({ ...base, state: 'available', list: [main, swing], currentId: '6' })).toBe('6|Swing|tok')
  })
  it('list available, an unlabelled sub-account', () => {
    expect(show({ ...base, state: 'available', list: [main, noLabel], currentId: '7' })).toBe('7|#7|tok')
  })
  it('the list could not be read (error) but an account is chosen: its number, never the main account / login account', () => {
    expect(show({ ...base, state: 'error', list: [], currentId: '6' })).toBe('6|#6|tok')
  })
  it('the list is still loading with an account chosen: the same', () => {
    expect(show({ ...base, state: 'loading', list: [], currentId: '6' })).toBe('6|#6|tok')
  })
  it('the list is available but does not contain the chosen account: the number again', () => {
    expect(show({ ...base, state: 'available', list: [main], currentId: '6' })).toBe('6|#6|tok')
  })
})
