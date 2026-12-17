// @vitest-environment jsdom
import { cleanup, fireEvent, screen, waitFor, within } from '@testing-library/react'
import { afterEach, expect, it, vi } from 'vitest'
import { getPositions } from '../../api/accountRead'
import { placeOrder } from '../../api/trading'
import { BTC, positionsView, remote, renderTrade, tradeData } from './fixtures/tradeFixtures'
import { BottomPanel } from './BottomPanel'
import { OrderForm } from './OrderForm'

vi.hoisted(() => vi.stubEnv('VITE_BACKEND', 'rust'))
vi.mock('../../api/rust/private', async (load) => ({
  ...await load<typeof import('../../api/rust/private')>(), connected: () => true,
}))
vi.mock('../../api/accountRead', async (load) => ({
  ...await load<typeof import('../../api/accountRead')>(), getPositions: vi.fn(),
}))
vi.mock('../../api/trading', async (load) => ({
  ...await load<typeof import('../../api/trading')>(), placeOrder: vi.fn(),
}))
vi.mock('../../app/streams/Platform', () => ({ usePlatformStatus: () => 'RUNNING' }))
vi.mock('../../app/streams/Streams', () => ({ useConnectionStatus: () => 'connected' }))
vi.mock('../../app/session/SessionProvider', () => ({ useSession: () => ({ authLost: vi.fn() }) }))
afterEach(() => { cleanup(); vi.resetAllMocks() })

it('confirms the selected mode and keeps it on the order', async () => {
  vi.mocked(placeOrder).mockResolvedValue({ exchOrderId: 7n, clientOrderId: 'web-test' })
  renderTrade(<OrderForm sym={BTC} />)
  fireEvent.click(screen.getByRole('button', { name: 'Isolated' }))
  fireEvent.change(screen.getByLabelText('Price (USDT)'), { target: { value: '65000' } })
  fireEvent.change(screen.getByLabelText('Quantity'), { target: { value: '0.01' } })
  fireEvent.click(screen.getByRole('button', { name: 'Buy BTC' }))
  const dialog = within(screen.getByRole('alertdialog'))
  expect(dialog.getByText('Isolated')).toBeTruthy()
  fireEvent.click(dialog.getByRole('button', { name: 'Place order' }))
  await waitFor(() => expect(placeOrder).toHaveBeenCalled())
  expect(vi.mocked(placeOrder).mock.calls[0]![1].marginMode).toBe('isolated')
})

it('closes the isolated short even when the first row is a cross long', async () => {
  const view = positionsView()
  view.positions.push({ ...view.positions[0]!, mode: 'isolated', net: { value: -50000000n, scale: 8 } })
  vi.mocked(getPositions).mockResolvedValue(view)
  vi.mocked(placeOrder).mockImplementation(async (_, o) => ({ exchOrderId: 7n, clientOrderId: o.clientOrderId }))
  renderTrade(<BottomPanel sym={BTC} />, tradeData({ positions: remote(view) }))
  fireEvent.mouseDown(screen.getByRole('tab', { name: /Positions/ }), { button: 0 })
  fireEvent.click(screen.getAllByRole('button', { name: 'Close position' })[1]!)
  const dialog = within(screen.getByRole('alertdialog'))
  expect(dialog.getByText('Isolated')).toBeTruthy()
  fireEvent.click(dialog.getByRole('button', { name: 'Close position' }))
  await waitFor(() => expect(placeOrder).toHaveBeenCalledTimes(1))
  const order = vi.mocked(placeOrder).mock.calls[0]![1]
  expect(order).toMatchObject({ marginMode: 'isolated', side: 'SIDE_BUY', reduceOnly: true, qty: 50000000n })
  expect(order.clientOrderId.length).toBeLessThanOrEqual(32)
})
