// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { useState } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { useAsyncAction } from '../hooks/useAsyncAction'
import { i18n } from '../i18n'
import {
  Button, Checkbox, ConfirmDialog, DataTable, DataTablePage, Dialog, directionOf, EmptyState, FormPage, FormSection, IconButton, LOADING, Menu, Notice, Num,
  NumberInput, PageLayout, Pagination, Panel, Select, StateView, stepDecimal, Tabs, Tag, TextInput, ToastProvider, Tooltip, TooltipProvider, useToast,
  type DataState,
} from './index'

afterEach(cleanup)

describe('Button', () => {
  it('defaults to type=button, and a loading button is busy and cannot be clicked again', () => {
    const onClick = vi.fn()
    const { rerender } = render(<Button onClick={onClick}>Buy</Button>)
    const b = screen.getByRole('button', { name: 'Buy' }) as HTMLButtonElement
    expect(b.type).toBe('button')
    fireEvent.click(b)
    expect(onClick).toHaveBeenCalledTimes(1)
    rerender(<Button onClick={onClick} loading variant="buy" size="lg" wide>Buy</Button>)
    expect(b.disabled).toBe(true)
    expect(b.getAttribute('aria-busy')).toBe('true')
    expect(b.className).toContain('ui-btn-buy')
    fireEvent.click(b)
    expect(onClick).toHaveBeenCalledTimes(1)
  })

  it('an icon button always carries a text label for screen readers and hover', () => {
    render(<IconButton icon="x" label="Close" />)
    const b = screen.getByRole('button', { name: 'Close' })
    expect(b.getAttribute('title')).toBe('Close')
    expect(b.querySelector('svg')?.getAttribute('aria-hidden')).toBe('true')
  })
})

describe('useAsyncAction', () => {
  function Probe({ action }: { action: () => Promise<void> }) {
    const [run, pending] = useAsyncAction(action)
    return <Button loading={pending} onClick={() => void run()}>Submit</Button>
  }

  it('shows the waiting state in the same render as the click, before any reply, and ignores a second click', async () => {
    let finish: () => void = () => undefined
    const action = vi.fn(() => new Promise<void>((resolve) => { finish = resolve }))
    render(<Probe action={action} />)
    const b = screen.getByRole('button', { name: 'Submit' }) as HTMLButtonElement
    fireEvent.click(b) // fireEvent 同步冲刷这一轮渲染：断言之前没有等任何异步
    expect(b.getAttribute('aria-busy')).toBe('true')
    fireEvent.click(b)
    expect(action).toHaveBeenCalledTimes(1)
    await act(async () => finish())
    expect(b.getAttribute('aria-busy')).toBeNull()
    fireEvent.click(b)
    expect(action).toHaveBeenCalledTimes(2)
  })

  it('leaves the waiting state when the action fails, and does not update an unmounted component', async () => {
    let fail: (e: Error) => void = () => undefined
    const seen: unknown[] = []
    function Failing() {
      const [run, pending] = useAsyncAction(() => new Promise<void>((_, reject) => { fail = reject }))
      return <Button loading={pending} onClick={() => void run().catch((e: unknown) => seen.push(e))}>Go</Button>
    }
    const { unmount } = render(<Failing />)
    fireEvent.click(screen.getByRole('button', { name: 'Go' }))
    await act(async () => fail(new Error('boom')))
    expect(seen).toHaveLength(1)
    expect(screen.getByRole('button', { name: 'Go' }).getAttribute('aria-busy')).toBeNull()
    fireEvent.click(screen.getByRole('button', { name: 'Go' }))
    unmount()
    await act(async () => fail(new Error('late')))
    expect(seen).toHaveLength(2)
  })
})

describe('TextInput', () => {
  it('has a label, and ties hint and error to the input so screen readers read them', () => {
    render(<TextInput label="Email" defaultValue="x" hint="We send a code" error="Not valid" suffix="@" />)
    const input = screen.getByLabelText('Email')
    expect(input.getAttribute('aria-invalid')).toBe('true')
    const ids = (input.getAttribute('aria-describedby') ?? '').split(' ')
    expect(ids.map((id) => document.getElementById(id)?.textContent)).toEqual(['We send a code', 'Not valid'])
  })
  it('without hint or error it is valid and describes nothing', () => {
    render(<TextInput label="Name" defaultValue="" numeric />)
    const input = screen.getByLabelText('Name')
    expect(input.getAttribute('aria-invalid')).toBe('false')
    expect(input.getAttribute('aria-describedby')).toBeNull()
    expect(input.className).toContain('num')
  })
})

describe('NumberInput: prices and quantities stay decimal strings', () => {
  it('stepDecimal moves on the step grid in integer arithmetic', () => {
    expect(stepDecimal('65124.50', 2, 50n, 1)).toBe('65125.00')
    expect(stepDecimal('65124.50', 2, 50n, -1)).toBe('65124.00')
    expect(stepDecimal('65124.70', 2, 50n, 1)).toBe('65125.00') // off the grid: up to the next grid point
    expect(stepDecimal('65124.70', 2, 50n, -1)).toBe('65124.50') // off the grid: down to the grid point below
    expect(stepDecimal('', 3, 1n, 1)).toBe('0.001')
    expect(stepDecimal('abc', 3, 1n, -1)).toBe('0.000') // never below the minimum
    expect(stepDecimal('0.002', 3, 1n, -1, 2n)).toBe('0.002')
    expect(stepDecimal('9007199254740993.01', 2, 1n, 1)).toBe('9007199254740993.02') // beyond 2^53: no precision loss
  })

  function Harness() {
    const [v, setV] = useState('1.0')
    return <NumberInput label="Quantity" value={v} onChange={setV} scale={1} step={5n} suffix="BTC" hint="Step 0.5" error={v === '' ? 'Enter a quantity' : undefined} />
  }

  it('steps with the buttons and with the arrow keys, and keeps what the user typed when it is invalid', () => {
    render(<Harness />)
    const input = screen.getByLabelText('Quantity') as HTMLInputElement
    fireEvent.click(screen.getByRole('button', { name: 'Increase Quantity' }))
    expect(input.value).toBe('1.5')
    fireEvent.click(screen.getByRole('button', { name: 'Decrease Quantity' }))
    fireEvent.keyDown(input, { key: 'ArrowUp' })
    fireEvent.keyDown(input, { key: 'ArrowUp' })
    expect(input.value).toBe('2.0')
    fireEvent.keyDown(input, { key: 'ArrowDown' })
    expect(input.value).toBe('1.5')
    fireEvent.keyDown(input, { key: 'a' })
    expect(input.value).toBe('1.5')
    fireEvent.change(input, { target: { value: '1.2x' } })
    expect(input.value).toBe('1.2x') // not cleared
    fireEvent.change(input, { target: { value: '' } })
    expect(screen.getByText('Enter a quantity')).toBeTruthy()
    expect(input.getAttribute('aria-invalid')).toBe('true')
    expect(input.getAttribute('inputmode')).toBe('decimal')
  })

  it('a disabled number input disables its step buttons', () => {
    render(<NumberInput label="Price" value="1" onChange={() => undefined} scale={0} step={1n} disabled />)
    expect((screen.getByRole('button', { name: 'Increase Price' }) as HTMLButtonElement).disabled).toBe(true)
    expect((screen.getByLabelText('Price') as HTMLInputElement).disabled).toBe(true)
  })
})

describe('Checkbox, Select, Tabs', () => {
  it('checkbox toggles through its label', () => {
    const onChange = vi.fn()
    render(<Checkbox label="Reduce only" checked={false} onChange={onChange} />)
    fireEvent.click(screen.getByLabelText('Reduce only'))
    expect(onChange).toHaveBeenCalledWith(true)
  })

  it('select is labelled, opens from the keyboard and reports the chosen value', async () => {
    const onChange = vi.fn()
    render(<Select label="Time in force" value="gtc" onChange={onChange} options={[{ value: 'gtc', label: 'GTC' }, { value: 'ioc', label: 'IOC' }, { value: 'fok', label: 'FOK', disabled: true }]} />)
    const trigger = screen.getByRole('combobox', { name: 'Time in force' })
    expect(trigger.textContent).toContain('GTC')
    fireEvent.keyDown(trigger, { key: 'Enter' })
    const ioc = await screen.findByRole('option', { name: 'IOC' })
    expect(screen.getByRole('option', { name: 'FOK' }).getAttribute('aria-disabled')).toBe('true')
    fireEvent.keyDown(ioc, { key: 'Enter' })
    expect(onChange).toHaveBeenCalledWith('ioc')
  })

  it('select can hide its label visually while keeping it for screen readers', () => {
    render(<Select label="Asset" hideLabel size="sm" value="a" onChange={() => undefined} options={[{ value: 'a', label: 'All' }]} />)
    expect(screen.getByText('Asset').className).toContain('sr-only')
    expect(screen.getByRole('combobox', { name: 'Asset' })).toBeTruthy()
  })

  it('tabs: one tablist, the selected tab is marked, a disabled tab cannot be chosen, content follows the value', () => {
    function T() {
      const [v, setV] = useState<'a' | 'b' | 'c'>('a')
      return <Tabs label="Bottom" value={v} onChange={setV} extra="note" items={[{ value: 'a', label: 'Positions', badge: 2, content: <p>pos</p> }, { value: 'b', label: 'Orders', content: <p>ord</p> }, { value: 'c', label: 'Trades', disabled: true, content: <p>trd</p> }]} />
    }
    render(<T />)
    expect(screen.getByRole('tablist', { name: 'Bottom' })).toBeTruthy()
    expect(screen.getByRole('tab', { name: /Positions/ }).getAttribute('aria-selected')).toBe('true')
    expect(screen.getByText('pos')).toBeTruthy()
    const orders = screen.getByRole('tab', { name: 'Orders' })
    fireEvent.mouseDown(orders, { button: 0 })
    expect(orders.getAttribute('aria-selected')).toBe('true')
    expect(screen.getByText('ord')).toBeTruthy()
    expect((screen.getByRole('tab', { name: 'Trades' }) as HTMLButtonElement).disabled).toBe(true)
    expect(screen.getByText('note')).toBeTruthy()
  })

  it('tabs without content render only the bar (segment variant)', () => {
    render(<Tabs variant="segment" label="Side" value="buy" onChange={() => undefined} items={[{ value: 'buy', label: 'Buy' }, { value: 'sell', label: 'Sell' }]} />)
    expect(screen.queryByRole('tabpanel')).toBeNull()
    expect(screen.getByRole('tablist').closest('.ui-tabs')?.className).toContain('ui-tabs-segment')
  })
})

describe('Dialog and ConfirmDialog', () => {
  it('dialog: titled, closes on Escape and with the close button', async () => {
    const onOpenChange = vi.fn()
    render(<Dialog open onOpenChange={onOpenChange} title="Adjust leverage" description="Max 10x" footer={<Button>OK</Button>}><p>body</p></Dialog>)
    const dialog = screen.getByRole('dialog', { name: 'Adjust leverage' })
    expect(within(dialog).getByText('Max 10x')).toBeTruthy()
    fireEvent.keyDown(dialog, { key: 'Escape' })
    expect(onOpenChange).toHaveBeenCalledWith(false)
    fireEvent.click(within(dialog).getByRole('button', { name: 'Close' }))
    expect(onOpenChange).toHaveBeenCalledTimes(2)
  })

  it('dialog without a description does not point aria-describedby at nothing', () => {
    render(<Dialog open onOpenChange={() => undefined} title="Plain" />)
    expect(screen.getByRole('dialog', { name: 'Plain' }).getAttribute('aria-describedby')).toBeNull()
  })

  it('ordinary confirmation: focus starts on the confirm button; confirming does not close by itself', async () => {
    const onConfirm = vi.fn()
    const onOpenChange = vi.fn()
    render(<ConfirmDialog open onOpenChange={onOpenChange} title="Transfer 500 USDT" confirmLabel="Transfer" onConfirm={onConfirm}><p>Moves funds.</p></ConfirmDialog>)
    const dialog = screen.getByRole('alertdialog', { name: 'Transfer 500 USDT' })
    expect(within(dialog).getByText('Moves funds.')).toBeTruthy()
    const confirm = within(dialog).getByRole('button', { name: 'Transfer' })
    await waitFor(() => expect(document.activeElement).toBe(confirm))
    fireEvent.click(confirm)
    expect(onConfirm).toHaveBeenCalledTimes(1)
    expect(onOpenChange).not.toHaveBeenCalled()
    fireEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }))
    expect(onOpenChange).toHaveBeenCalledWith(false)
  })

  it('irreversible confirmation: the confirm button is not the default focus, so Enter cannot trigger it by accident', async () => {
    const onConfirm = vi.fn()
    render(<ConfirmDialog open onOpenChange={() => undefined} title="Freeze account" confirmLabel="Freeze account" cancelLabel="Keep" danger onConfirm={onConfirm}><p>Cannot be undone.</p></ConfirmDialog>)
    const dialog = screen.getByRole('alertdialog')
    const cancel = within(dialog).getByRole('button', { name: 'Keep' })
    await waitFor(() => expect(document.activeElement).toBe(cancel))
    expect(within(dialog).getByRole('button', { name: 'Freeze account' }).className).toContain('ui-btn-danger')
    expect(onConfirm).not.toHaveBeenCalled()
  })

  it('while the confirmation is pending both buttons are locked and Escape does not close it', () => {
    const onOpenChange = vi.fn()
    const { rerender } = render(<ConfirmDialog open onOpenChange={onOpenChange} title="T" confirmLabel="Go" pending onConfirm={() => undefined}>x</ConfirmDialog>)
    fireEvent.keyDown(screen.getByRole('alertdialog'), { key: 'Escape' })
    expect(onOpenChange).not.toHaveBeenCalled()
    rerender(<ConfirmDialog open onOpenChange={onOpenChange} title="T" confirmLabel="Go" onConfirm={() => undefined}>x</ConfirmDialog>)
    fireEvent.keyDown(screen.getByRole('alertdialog'), { key: 'Escape' })
    expect(onOpenChange).toHaveBeenCalledWith(false) // 不在进行中时 Esc 照常关
    rerender(<ConfirmDialog open onOpenChange={onOpenChange} title="T" confirmLabel="Go" pending onConfirm={() => undefined}>x</ConfirmDialog>)
    expect((screen.getByRole('button', { name: 'Go' }) as HTMLButtonElement).disabled).toBe(true)
    expect((screen.getByRole('button', { name: 'Cancel' }) as HTMLButtonElement).disabled).toBe(true)
  })
})

describe('Menu and Tooltip', () => {
  it('menu: items, a radio group and a checkbox item, all reachable from the keyboard', async () => {
    const onSelect = vi.fn()
    const onRadio = vi.fn()
    const onCheck = vi.fn()
    render(
      <Menu
        trigger={<Button>Open</Button>}
        entries={[
          { kind: 'label', label: 'Section' },
          { kind: 'item', label: 'Security', onSelect },
          { kind: 'item', label: 'Gone', onSelect, disabled: true, danger: true },
          { kind: 'separator' },
          { kind: 'radio', label: 'Theme', value: 'dark', onChange: onRadio, options: [{ value: 'dark', label: 'Dark' }, { value: 'light', label: 'Light' }] },
          { kind: 'check', label: 'Confirm orders', checked: true, onChange: onCheck },
        ]}
      />,
    )
    fireEvent.keyDown(screen.getByRole('button', { name: 'Open' }), { key: 'Enter' })
    const menu = await screen.findByRole('menu')
    expect(within(menu).getByRole('menuitemradio', { name: 'Dark' }).getAttribute('aria-checked')).toBe('true')
    fireEvent.click(within(menu).getByRole('menuitemradio', { name: 'Light' }))
    expect(onRadio).toHaveBeenCalledWith('light')
    fireEvent.click(within(menu).getByRole('menuitemcheckbox', { name: 'Confirm orders' }))
    expect(onCheck).toHaveBeenCalledWith(false)
    expect(screen.getByRole('menu')).toBeTruthy() // 单选与勾选不关菜单，可以连着改几项
    expect(within(menu).getByRole('menuitem', { name: 'Gone' }).getAttribute('aria-disabled')).toBe('true')
    fireEvent.click(within(menu).getByRole('menuitem', { name: 'Security' }))
    expect(onSelect).toHaveBeenCalledTimes(1)
  })

  it('tooltip shows its content when the trigger takes focus', async () => {
    render(<TooltipProvider delayDuration={0}><Tooltip content="1,234,567.89 USDT"><Button>1.23M</Button></Tooltip></TooltipProvider>)
    fireEvent.focus(screen.getByRole('button', { name: '1.23M' }))
    expect((await screen.findAllByText('1,234,567.89 USDT')).length).toBeGreaterThan(0)
  })
})

describe('Toast', () => {
  function Fire() {
    const toast = useToast()
    return (
      <>
        <Button onClick={() => toast({ kind: 'fill', title: 'Order filled', description: '0.2 BTC' })}>fill</Button>
        <Button onClick={() => toast({ kind: 'reject', title: 'Order rejected' })}>reject</Button>
        <Button onClick={() => toast({ kind: 'cancel', title: 'Order cancelled' })}>cancel</Button>
      </>
    )
  }

  it('fill, reject and cancel are told apart by class and icon, and a toast can be dismissed', async () => {
    render(<ToastProvider><Fire /></ToastProvider>)
    fireEvent.click(screen.getByRole('button', { name: 'fill' }))
    fireEvent.click(screen.getByRole('button', { name: 'reject' }))
    fireEvent.click(screen.getByRole('button', { name: 'cancel' }))
    const filled = (await screen.findByText('Order filled')).closest('.ui-toast') as HTMLElement
    const rejected = screen.getByText('Order rejected').closest('.ui-toast') as HTMLElement
    const cancelled = screen.getByText('Order cancelled').closest('.ui-toast') as HTMLElement
    expect([filled.className, rejected.className, cancelled.className]).toEqual(['ui-toast ui-toast-fill', 'ui-toast ui-toast-reject', 'ui-toast ui-toast-cancel'])
    const paths = [filled, rejected, cancelled].map((el) => el.querySelector('.ui-toast-icon path')?.getAttribute('d'))
    expect(new Set(paths).size).toBe(3)
    expect(within(filled).getByText('0.2 BTC')).toBeTruthy()
    fireEvent.click(within(rejected).getByRole('button', { name: 'Dismiss notification' }))
    await waitFor(() => expect(screen.queryByText('Order rejected')).toBeNull())
    expect(screen.getByText('Order filled')).toBeTruthy()
  })

  it('keeps at most four toasts on screen', async () => {
    function Many() {
      const toast = useToast()
      return <Button onClick={() => { for (let i = 1; i <= 6; i++) toast({ kind: 'info', title: `n${i}` }) }}>many</Button>
    }
    render(<ToastProvider><Many /></ToastProvider>)
    fireEvent.click(screen.getByRole('button', { name: 'many' }))
    await screen.findByText('n6')
    expect(screen.queryByText('n1')).toBeNull()
    expect(screen.queryByText('n2')).toBeNull()
    expect(screen.getByText('n3')).toBeTruthy()
  })

  it('useToast outside the provider is a programming error', () => {
    const Bad = () => { useToast(); return null }
    const quiet = vi.spyOn(console, 'error').mockImplementation(() => undefined)
    expect(() => render(<Bad />)).toThrow(/ToastProvider/)
    quiet.mockRestore()
  })
})

describe('the five data states', () => {
  const cases: [DataState, string][] = [
    [{ kind: 'empty' }, 'state-empty'],
    [{ kind: 'error', onRetry: () => undefined }, 'state-error'],
    [{ kind: 'stale' }, 'state-stale'],
    [{ kind: 'unavailable' }, 'state-unavailable'],
  ]
  it.each(cases)('%j renders its own block instead of the content', (state, testId) => {
    render(<StateView state={state}><p>content</p></StateView>)
    expect(screen.getByTestId(testId)).toBeTruthy()
    expect(screen.queryByText('content')).toBeNull()
  })

  it('loading is a skeleton, not a spinner over the page; ready shows the content', () => {
    const { rerender } = render(<StateView state={LOADING} skeletonRows={5}><p>content</p></StateView>)
    expect(screen.getByRole('status', { name: 'Loading' }).querySelectorAll('.ui-skeleton-row')).toHaveLength(5)
    rerender(<StateView state={{ kind: 'ready' }}><p>content</p></StateView>)
    expect(screen.getByText('content')).toBeTruthy()
  })

  it('error offers a retry and room for details; "not enabled" is not an error', () => {
    const onRetry = vi.fn()
    render(<><StateView state={{ kind: 'error', message: 'Could not load orders', detail: <code>9003</code>, onRetry }}>x</StateView><StateView state={{ kind: 'unavailable' }}>y</StateView></>)
    const error = screen.getByRole('alert')
    expect(within(error).getByText('Could not load orders')).toBeTruthy()
    expect(within(error).getByText('9003')).toBeTruthy()
    fireEvent.click(within(error).getByRole('button', { name: 'Retry' }))
    expect(onRetry).toHaveBeenCalledTimes(1)
    expect(screen.getByTestId('state-unavailable').getAttribute('role')).toBeNull()
    expect(screen.getByText('Not enabled in this environment')).toBeTruthy()
  })

  it('custom messages replace the defaults for empty and stale', () => {
    render(<><EmptyState>No positions</EmptyState><StateView state={{ kind: 'stale', message: 'Mark price is stale' }}>x</StateView></>)
    expect(screen.getByText('No positions')).toBeTruthy()
    expect(screen.getByText('Mark price is stale')).toBeTruthy()
  })
})

describe('Panel, DataTable, Pagination', () => {
  it('panel: title bar, actions, and a state drawn inside the body', () => {
    const { rerender } = render(<Panel title="Positions" actions={<span>mark price</span>} flush data-testid="p"><p>rows</p></Panel>)
    const panel = screen.getByTestId('p')
    expect(within(panel).getByRole('heading', { name: 'Positions' })).toBeTruthy()
    expect(within(panel).getByText('mark price')).toBeTruthy()
    expect(panel.querySelector('.ui-panel-body')?.className).toContain('ui-panel-flush')
    rerender(<Panel state={{ kind: 'unavailable' }} data-testid="p"><p>rows</p></Panel>)
    expect(within(screen.getByTestId('p')).queryByRole('heading')).toBeNull()
    expect(within(screen.getByTestId('p')).getByTestId('state-unavailable')).toBeTruthy()
  })

  interface Row { id: string; price: string }
  const columns = [
    { key: 'id', header: 'Order ID', numeric: true, align: 'left' as const, render: (r: Row) => r.id },
    { key: 'price', header: 'Price', numeric: true, render: (r: Row) => r.price },
    { key: 'note', header: 'Note', align: 'right' as const, render: () => 'n' },
  ]
  it('table: numeric columns are tabular and right-aligned unless told otherwise', () => {
    render(<DataTable label="Orders" columns={columns} rows={[{ id: '7', price: '65,124.50' }]} rowKey={(r) => r.id} />)
    const table = screen.getByRole('table', { name: 'Orders' })
    const cells = within(table).getAllByRole('cell')
    expect(cells.map((c) => c.className)).toEqual(['num', 'r num', 'r'])
    expect(within(table).getAllByRole('columnheader').map((h) => h.className)).toEqual(['', 'r', 'r'])
  })

  it('table: no rows shows the empty state under the header; other states replace the body', () => {
    const { rerender } = render(<DataTable label="Orders" columns={columns} rows={[]} rowKey={(r) => r.id} emptyMessage="No orders yet" />)
    expect(screen.getAllByRole('columnheader')).toHaveLength(3)
    expect(screen.getByText('No orders yet')).toBeTruthy()
    rerender(<DataTable label="Orders" columns={columns} rows={[{ id: '7', price: '1' }]} rowKey={(r) => r.id} state={LOADING} />)
    expect(screen.queryByRole('cell')).toBeNull()
    expect(screen.getByRole('status', { name: 'Loading' })).toBeTruthy()
  })

  it('pagination: previous and next are disabled at the ends', () => {
    const onPrev = vi.fn()
    const onNext = vi.fn()
    const { rerender } = render(<Pagination page={1} hasPrev={false} hasNext onPrev={onPrev} onNext={onNext} />)
    expect(screen.getByRole('navigation', { name: 'Pagination' })).toBeTruthy()
    expect((screen.getByRole('button', { name: 'Previous page' }) as HTMLButtonElement).disabled).toBe(true)
    fireEvent.click(screen.getByRole('button', { name: 'Next page' }))
    expect(onNext).toHaveBeenCalledTimes(1)
    expect(screen.getByText('Page 1')).toBeTruthy()
    rerender(<Pagination page={2} hasPrev hasNext={false} onPrev={onPrev} onNext={onNext} disabled />)
    expect((screen.getByRole('button', { name: 'Previous page' }) as HTMLButtonElement).disabled).toBe(true)
  })
})

describe('numbers, tags, notices: colour is never the only signal', () => {
  it('direction comes from the decimal string, without going through number', () => {
    expect(['1.25', '-0.80', '0.00', '-0.00', '+3', '9007199254740993'].map(directionOf)).toEqual(['up', 'down', 'flat', 'flat', 'up', 'up'])
  })

  it('a signed number carries its sign as text as well as its colour; missing data is a dash, not 0', () => {
    render(<><Num value="1.25%" signed /><Num value="-0.80%" signed /><Num value="0.00%" signed /><Num value={null} /><Num value="65000" direction="down" suffix=" USDT" /></>)
    expect(screen.getByText('+1.25%').className).toBe('num up')
    expect(screen.getByText('-0.80%').className).toBe('num down')
    expect(screen.getByText('0.00%').className).toBe('num')
    expect(screen.getByText('—').className).toContain('faint')
    expect(screen.getByText('65000 USDT').className).toBe('num down')
  })

  it('tags say their status in words; notices announce politely unless they are errors', () => {
    render(<><Tag tone="warn">Partially filled</Tag><Tag>Open</Tag><Notice kind="warn" title="Careful" action={<Button>Fix</Button>}>body</Notice><Notice kind="danger">Liquidation</Notice><Notice /></>)
    expect(screen.getByText('Partially filled').className).toBe('ui-tag ui-tag-warn')
    expect(screen.getByText('Open').className).toBe('ui-tag ui-tag-neutral')
    expect(screen.getByRole('alert').textContent).toContain('Liquidation')
    expect(screen.getAllByRole('status')).toHaveLength(2)
    expect(screen.getByRole('button', { name: 'Fix' })).toBeTruthy()
  })
})

describe('layout templates', () => {
  it('data table page: notice, filters, table, pagination in a fixed order', () => {
    render(<DataTablePage title="Ledger" description="d" actions={<Button>Export</Button>} notice={<p>n</p>} filters={<p>f</p>} table={<p>t</p>} pagination={<p>p</p>} />)
    expect(screen.getByRole('heading', { level: 1, name: 'Ledger' })).toBeTruthy()
    expect(screen.getByRole('main').textContent).toBe('LedgerdExportnftp')
  })

  it('form page: single column form whose submit goes through onSubmit', () => {
    const onSubmit = vi.fn((e: { preventDefault: () => void }) => e.preventDefault())
    render(<FormPage title="Change password" onSubmit={onSubmit} feedback={<p>fb</p>} footer={<Button type="submit">Save</Button>}><FormSection title="Passwords"><TextInput label="New" defaultValue="" /></FormSection></FormPage>)
    expect(screen.getByRole('main').className).toContain('ui-page-narrow')
    expect(screen.getByRole('group', { name: 'Passwords' })).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: 'Save' }))
    expect(onSubmit).toHaveBeenCalledTimes(1)
  })

  it('page layout draws its title as the page heading', () => {
    render(<><PageLayout title="A">x</PageLayout></>)
    expect(screen.getByRole('heading', { name: 'A' })).toBeTruthy()
  })
})

describe('Tag tones', () => {
  it('"ok" is the success/normal tone and is its own class, not the market-direction "up": red-up must not turn "Connected" or "Active" red', () => {
    render(<><Tag tone="ok">Active</Tag><Tag tone="up">Up</Tag></>)
    expect(screen.getByText('Active').className).toContain('ui-tag-ok')
    expect(screen.getByText('Active').className).not.toContain('ui-tag-up')
    expect(screen.getByText('Up').className).toContain('ui-tag-up')
  })
})

describe('base components follow the interface language', () => {
  it('built-in words (retry, close, loading…) come from the language pack', async () => {
    await i18n.changeLanguage('zh-Hant')
    render(<StateView state={{ kind: 'error', onRetry: () => undefined }}>x</StateView>)
    expect(screen.getByRole('button', { name: '重試' })).toBeTruthy()
    expect(screen.getByText('載入失敗')).toBeTruthy()
  })
})
