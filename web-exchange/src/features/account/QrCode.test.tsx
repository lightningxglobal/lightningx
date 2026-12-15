// @vitest-environment jsdom
import { cleanup, render, screen, waitFor } from '@testing-library/react'
import qrcode from 'qrcode-generator'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { QrCode } from './QrCode'

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
})

const URI = 'otpauth://totp/Exchange:demo?secret=ABCDEFGHIJKLMNOP&issuer=Exchange'

describe('QrCode', () => {
  it('draws the address as an inline SVG with a label, a white quiet zone and the same modules the library computes', async () => {
    render(<QrCode text={URI} label="scan me" />)
    const svg = await screen.findByRole('img', { name: 'scan me' })
    expect(svg.tagName.toLowerCase()).toBe('svg')
    const ref = qrcode(0, 'M')
    ref.addData(URI)
    ref.make()
    const n = ref.getModuleCount()
    expect(svg.getAttribute('viewBox')).toBe(`0 0 ${n + 8} ${n + 8}`) // 4 modules of quiet zone on every side
    const d = svg.querySelector('path')?.getAttribute('d') ?? ''
    let dark = 0
    for (let y = 0; y < n; y++) for (let x = 0; x < n; x++) if (ref.isDark(y, x)) dark++
    expect(d.split('z').filter((p) => p !== '')).toHaveLength(dark)
    expect(svg.querySelector('rect')?.getAttribute('class')).toBe('acct-qr-bg') // the white background is part of the image
  })

  it('writes to no storage, makes no network request, and logs nothing', async () => {
    const set = vi.spyOn(Storage.prototype, 'setItem')
    const fetchSpy = vi.fn()
    vi.stubGlobal('fetch', fetchSpy)
    const log = vi.spyOn(console, 'log')
    const err = vi.spyOn(console, 'error')
    render(<QrCode text={URI} label="scan me" />)
    await screen.findByRole('img', { name: 'scan me' })
    expect(set).not.toHaveBeenCalled()
    expect(fetchSpy).not.toHaveBeenCalled()
    expect(log).not.toHaveBeenCalled()
    expect(err).not.toHaveBeenCalled()
    vi.unstubAllGlobals()
  })

  it('is destroyed with the component, and draws nothing when the content cannot be encoded', async () => {
    const { unmount } = render(<QrCode text={URI} label="scan me" />)
    await screen.findByRole('img', { name: 'scan me' })
    unmount()
    expect(screen.queryByRole('img', { name: 'scan me' })).toBeNull()
    render(<QrCode text={'x'.repeat(5000)} label="too big" />)
    await waitFor(() => expect(screen.queryByRole('img', { name: 'too big' })).toBeNull())
  })
})
