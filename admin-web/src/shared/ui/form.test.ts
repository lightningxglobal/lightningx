import { describe, expect, it } from 'vitest'
import { mount } from '@vue/test-utils'
import { AmountInput, Input, sanitizeAmount, Select, Textarea } from './index'

describe('Input / Textarea / Select', () => {
  it('Input：label 关联、v-model、hint 与 error 通过 aria-describedby', async () => {
    const w = mount(Input, { props: { label: 'L', hint: 'H', error: 'E', modelValue: '', 'onUpdate:modelValue': (v: string) => w.setProps({ modelValue: v }) } })
    const input = w.find('input')
    expect(w.find('label').attributes('for')).toBe(input.attributes('id'))
    expect(input.attributes('aria-invalid')).toBe('true')
    expect(input.attributes('aria-describedby')!.split(' ')).toHaveLength(2)
    await input.setValue('abc')
    expect(w.emitted('update:modelValue')![0]).toEqual(['abc'])
  })
  it('Input 无 hint／error 时没有 aria-invalid／describedby；可禁用', () => {
    const w = mount(Input, { props: { label: 'L', disabled: true, type: 'password' } })
    expect(w.find('input').attributes('aria-invalid')).toBeUndefined()
    expect(w.find('input').attributes('aria-describedby')).toBeUndefined()
    expect(w.find('input').attributes('disabled')).toBeDefined()
    expect(w.find('input').attributes('type')).toBe('password')
  })
  it('Textarea：v-model 与 error', async () => {
    const w = mount(Textarea, { props: { label: 'L', error: 'E', hint: 'H' } })
    expect(w.find('textarea').attributes('aria-invalid')).toBe('true')
    await w.find('textarea').setValue('x')
    expect(w.emitted('update:modelValue')![0]).toEqual(['x'])
    expect(w.find('label').attributes('for')).toBe(w.find('textarea').attributes('id'))
  })
  it('Textarea 无错误', () => {
    const w = mount(Textarea, { props: { label: 'L' } })
    expect(w.find('textarea').attributes('aria-describedby')).toBeUndefined()
  })
  it('Select：选项与 v-model', async () => {
    const w = mount(Select, {
      props: { label: 'L', options: [{ value: 'a', label: 'A' }, { value: 'b', label: 'B' }], error: 'E', hint: 'H' },
    })
    expect(w.findAll('option')).toHaveLength(2)
    await w.find('select').setValue('b')
    expect(w.emitted('update:modelValue')![0]).toEqual(['b'])
    expect(w.find('select').attributes('aria-invalid')).toBe('true')
    expect(w.find('label').attributes('for')).toBe(w.find('select').attributes('id'))
  })
  it('Select 无错误', () => {
    const w = mount(Select, { props: { label: 'L', options: [] } })
    expect(w.find('select').attributes('aria-describedby')).toBeUndefined()
  })
})

describe('sanitizeAmount', () => {
  it.each([
    ['', ''],
    ['123', '123'],
    ['1.5', '1.5'],
    ['1,234.56', '1234.56'],
    ['1.2.3', '1.23'],
    ['abc1e5', '15'],
    ['-12', '12'],
    ['.5', '.5'],
    [' 1 2 ', '12'],
    ['１２', ''],
    ['12345678901234567890.123456789012', '12345678901234567890.123456789012'],
  ])('%j -> %j', (raw, want) => {
    expect(sanitizeAmount(raw)).toBe(want)
  })
})

describe('AmountInput', () => {
  it('输入被过滤并以字符串 emit（不丢精度）', async () => {
    const w = mount(AmountInput, { props: { label: 'L' } })
    const input = w.find('input')
    await input.setValue('12345678901234567890.123456789x')
    expect(w.emitted('update:modelValue')![0]).toEqual(['12345678901234567890.123456789'])
    expect((input.element as HTMLInputElement).value).toBe('12345678901234567890.123456789')
  })
  it('只允许一个小数点', async () => {
    const w = mount(AmountInput, { props: { label: 'L' } })
    await w.find('input').setValue('1.2.3')
    expect(w.emitted('update:modelValue')![0]).toEqual(['1.23'])
  })
  it('粘贴被过滤并插入到光标处', async () => {
    const w = mount(AmountInput, { props: { label: 'L', modelValue: '10' } })
    const el = w.find('input').element as HTMLInputElement
    el.value = '10'
    el.setSelectionRange(1, 1)
    const ev = new Event('paste', { cancelable: true, bubbles: true }) as ClipboardEvent
    Object.defineProperty(ev, 'clipboardData', { value: { getData: () => '$2,5.5abc' } })
    el.dispatchEvent(ev)
    expect(ev.defaultPrevented).toBe(true)
    expect(w.emitted('update:modelValue')![0]).toEqual(['125.50'])
  })
  it('粘贴无 clipboardData 时不改值', async () => {
    const w = mount(AmountInput, { props: { label: 'L', modelValue: '7' } })
    const el = w.find('input').element as HTMLInputElement
    el.value = '7'
    const ev = new Event('paste', { cancelable: true, bubbles: true })
    el.dispatchEvent(ev)
    expect(ev.defaultPrevented).toBe(true)
    expect(el.value).toBe('7')
  })
  it('属性：inputmode=decimal、type=text、错误关联', () => {
    const w = mount(AmountInput, { props: { label: 'L', error: 'E', hint: 'H' } })
    const i = w.find('input')
    expect(i.attributes('inputmode')).toBe('decimal')
    expect(i.attributes('type')).toBe('text')
    expect(i.attributes('aria-invalid')).toBe('true')
    expect(w.find('label').attributes('for')).toBe(i.attributes('id'))
  })
  it('无错误无提示', () => {
    const w = mount(AmountInput, { props: { label: 'L', disabled: true } })
    expect(w.find('input').attributes('aria-describedby')).toBeUndefined()
  })
})
