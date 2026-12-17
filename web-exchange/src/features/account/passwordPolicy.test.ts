import { expect, it } from 'vitest'
import { strongPassword } from './common'

it('requires four classes, eight characters and at most 128 UTF-8 bytes', () => {
  for (const value of ['12345678', 'Password123!', 'P@ssw0rd!', 'Welcome#2025', 'LightningX2026!', 'NoDigit!', 'no-upper1', 'NO-LOWER1', 'NoSymbol1', 'Short1!', 'A1!a😀', 'P@ssw0rd', 'Aa1!' + '😀'.repeat(32)]) {
    expect(strongPassword(value)).toBe(false)
  }
  expect(strongPassword('Abcd123!')).toBe(true)
  expect(strongPassword('Aa1!' + '😀'.repeat(31))).toBe(true)
})
