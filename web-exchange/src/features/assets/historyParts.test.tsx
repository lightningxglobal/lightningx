// @vitest-environment jsdom
import { act, cleanup, render, screen } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { acceptWidth, RecordList, WIDTH_HYSTERESIS } from './HistoryParts'

afterEach(() => { cleanup(); vi.unstubAllGlobals() })

describe('acceptWidth (hysteresis against scrollbar flapping)', () => {
  it('takes the first measurement, ignores changes smaller than the hysteresis, follows real resizes', () => {
    expect(acceptWidth(null, 600.4)).toBe(600)
    expect(acceptWidth(600, 600 + WIDTH_HYSTERESIS - 1)).toBe(600)
    expect(acceptWidth(600, 600 - WIDTH_HYSTERESIS + 1)).toBe(600)
    expect(acceptWidth(600, 600 + WIDTH_HYSTERESIS)).toBe(616)
    expect(acceptWidth(600, 300)).toBe(300)
  })
  it('an element with no layout is "unknown", not zero', () => {
    expect(acceptWidth(600, 0)).toBeNull()
    expect(acceptWidth(null, 0)).toBeNull()
  })
})

describe('RecordList switching between table and cards', () => {
  it('a container that wobbles around the card threshold by a scrollbar width does not flip back and forth', () => {
    let notify: (w: number) => void = () => undefined
    let width = 565
    class FakeRO {
      constructor(cb: (e: { contentRect: { width: number } }[]) => void) { notify = (w) => cb([{ contentRect: { width: w } }]) }
      observe() {}
      disconnect() {}
    }
    vi.stubGlobal('ResizeObserver', FakeRO)
    vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(() => ({ width } as DOMRect))
    render(<RecordList label="rows" columns={[{ key: 'a', header: 'A', render: () => 'x' }]} rows={[1]} rowKey={String} state={{ kind: 'ready' }} emptyMessage="none" card={() => ({ title: 'T', fields: [] })} />)
    expect(screen.queryByRole('table')).not.toBeNull() // 565 ≥ 560：表格
    act(() => notify(550)) // 滚动条出现，宽度小了 15 像素：不切
    expect(screen.queryByRole('table')).not.toBeNull()
    act(() => notify(565))
    expect(screen.queryByRole('table')).not.toBeNull()
    act(() => notify(500)) // 真的变窄：切成卡片
    expect(screen.queryByRole('table')).toBeNull()
    act(() => notify(515)) // 滚动条消失，宽度大了 15 像素：不切回
    expect(screen.queryByRole('table')).toBeNull()
    width = 0
  })
})
