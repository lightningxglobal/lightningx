// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, describe, expect, it } from 'vitest'
import { i18n } from '../../shared/i18n'
import { groupKey, otpParams, secretMatches, SeedPanel } from './EnrollSteps'

afterEach(cleanup)

describe('groupKey / otpParams', () => {
  it('groups the key in fours and ignores existing spaces', () => {
    expect(groupKey('JBSWY3DPEHPK3PXP')).toBe('JBSW Y3DP EHPK 3PXP')
    expect(groupKey('JBSW Y3DP EHPK 3PXP')).toBe('JBSW Y3DP EHPK 3PXP')
    expect(groupKey('ABCDEF')).toBe('ABCD EF')
    expect(groupKey('')).toBe('')
  })
  it('reads digits and period only when the address carries them, and only plain numbers', () => {
    expect(otpParams('otpauth://totp/Site:alice?secret=ABC&issuer=Site&digits=6&period=30')).toEqual({ digits: '6', period: '30' })
    expect(otpParams('otpauth://totp/Site:alice?secret=ABC&issuer=Site')).toEqual({})
    expect(otpParams('otpauth://totp/x?digits=<b>&period=-1')).toEqual({})
    expect(otpParams('not a url')).toEqual({})
    // only believable values are shown: 6–8 digits, a 15–120 second period
    expect(otpParams('otpauth://totp/x?digits=5&period=30')).toEqual({ period: '30' })
    expect(otpParams('otpauth://totp/x?digits=9&period=14')).toEqual({})
    expect(otpParams('otpauth://totp/x?digits=8&period=120')).toEqual({ digits: '8', period: '120' })
    expect(otpParams('otpauth://totp/x?digits=6&period=121')).toEqual({ digits: '6' })
    expect(otpParams('otpauth://totp/x?digits=6&period=0030')).toEqual({ digits: '6' })
  })
})

describe('secretMatches', () => {
  it('compares the address\'s secret with the key, ignoring case and spaces; anything unreadable is a mismatch', () => {
    expect(secretMatches('JBSWY3DPEHPK3PXP', 'otpauth://totp/S:a?secret=JBSWY3DPEHPK3PXP&issuer=S')).toBe(true)
    expect(secretMatches('jbsw y3dp ehpk 3pxp', 'otpauth://totp/S:a?secret=JBSWY3DPEHPK3PXP')).toBe(true)
    expect(secretMatches('JBSWY3DPEHPK3PXP', 'otpauth://totp/S:a?secret=AAAAAAAAAAAAAAAA')).toBe(false)
    expect(secretMatches('JBSWY3DPEHPK3PXP', 'otpauth://totp/S:a?issuer=S')).toBe(false)
    expect(secretMatches('', 'otpauth://totp/S:a?secret=')).toBe(false)
    expect(secretMatches('JBSWY3DPEHPK3PXP', 'garbage')).toBe(false)
  })
})

describe('SeedPanel', () => {
  const uri = 'otpauth://totp/Site:alice?secret=JBSWY3DPEHPK3PXP&issuer=Site&digits=6&period=30'
  it('shows the parameters the response carries', async () => {
    render(<SeedPanel seed="JBSWY3DPEHPK3PXP" uri={uri} />)
    fireEvent.click(screen.getByRole('button', { name: 'Cannot scan? Enter the key by hand' }))
    expect(screen.getByText('Digits').nextElementSibling?.textContent).toBe('6')
    expect(screen.getByText('Period').nextElementSibling?.textContent).toBe('30 seconds')
    expect(screen.getByTestId('manual-key').textContent).toBe('JBSW Y3DP EHPK 3PXP')
  })
  it('has Traditional Chinese copy', async () => {
    await i18n.changeLanguage('zh-Hant')
    render(<SeedPanel seed="JBSWY3DPEHPK3PXP" uri={uri} />)
    expect(screen.getByRole('button', { name: '無法掃描？手動輸入金鑰' })).toBeTruthy()
  })
})
