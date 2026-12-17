import { describe, expect, it } from 'vitest'
import { byteLength, validateGroup, validateInstrument, validateReason, validateRef } from './validate.ts'

describe('危险操作表单校验', () => {
  it('ref：必填；按字节 1–64；无控制字符', () => {
    expect(validateRef('')).toBe('required')
    expect(validateRef('INC-42')).toBeNull()
    expect(validateRef('a'.repeat(64))).toBeNull()
    expect(validateRef('a'.repeat(65))).toBe('too_long')
    // 中文一字三字节：21 字＝63 字节可以，22 字＝66 字节不行（按字符数算会放过去）
    expect(byteLength('事'.repeat(21))).toBe(63)
    expect(validateRef('事'.repeat(21))).toBeNull()
    expect(validateRef('事'.repeat(22))).toBe('too_long')
    expect(validateRef('a\nb')).toBe('control')
    expect(validateRef('a\u0000b')).toBe('control')
    expect(validateRef('a\u007fb')).toBe('control')
    expect(validateRef('a\u0085b')).toBe('control')
  })

  it('reason：必填；按字符 1–128（中文一字算一个）；无控制字符', () => {
    expect(validateReason('')).toBe('required')
    expect(validateReason('事'.repeat(128))).toBeNull()
    expect(validateReason('事'.repeat(129))).toBe('too_long')
    // 码点计数：一个增补平面字符算一个字符
    expect(validateReason('😀'.repeat(128))).toBeNull()
    expect(validateReason('😀'.repeat(129))).toBe('too_long')
    expect(validateReason('a\tb')).toBe('control')
  })

  it('目标组：all 或数字；合约：非空、无空白与控制字符', () => {
    expect(validateGroup('all')).toBeNull()
    expect(validateGroup('7')).toBeNull()
    expect(validateGroup('')).toBe('required')
    expect(validateGroup('ALL')).toBe('invalid')
    expect(validateGroup('1,2')).toBe('invalid')
    expect(validateInstrument('BTC-PERP')).toBeNull()
    expect(validateInstrument('')).toBe('required')
    expect(validateInstrument('BTC PERP')).toBe('invalid')
    expect(validateInstrument('x'.repeat(65))).toBe('too_long')
  })
})
