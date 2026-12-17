import { afterEach, describe, expect, it, onTestFinished, vi } from 'vitest'
import { flushPromises, type VueWrapper } from '@vue/test-utils'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { UnreachableError } from '../../api/client.ts'
import { err } from '../../api/mock/writes.ts'
import { createMockApi } from '../../api/mock/index.ts'
import type { InstrumentCatalogItem, MatcherInstrumentsResponse } from '../../api/generated/adminApi.ts'
import { useApi, setApi } from '../../api/index.ts'
import { mountApp } from '../../test-utils.ts'

type W = VueWrapper
const q = (w: W, id: string) => w.find(`[data-testid="${id}"]`)
const has = (w: W, id: string) => q(w, id).exists()

// 真实响应样例：取自 services/admin/contracts/admin-openapi.json 里 getMatcherInstruments 的 200 示例（不是手写的假对象）。
const spec = JSON.parse(readFileSync(resolve(__dirname, '../../../../services/admin/contracts/admin-openapi.json'), 'utf8')) as {
  paths: Record<string, { get?: { responses: Record<string, { content?: { 'application/json': { example?: unknown } } }> } }>
}
const EXAMPLE = spec.paths['/api/pri/v1/admin/matcher/instances/{instance}/instruments/{id}']?.get?.responses['200']?.content?.['application/json'].example as MatcherInstrumentsResponse

afterEach(() => {
  document.body.innerHTML = ''
  localStorage.clear()
  sessionStorage.clear()
  history.replaceState({}, '', '/')
})

async function open(btcInstance: number | null = 1) {
  const token = 'mock:instrument-admin'
  const base = createMockApi(() => token)
  const m = await mountApp('/instruments', { token, api: {
    ...base,
    async getInstrumentCatalog() {
      const catalog = await base.getInstrumentCatalog()
      return { ...catalog, items: catalog.items?.map((item) => {
        // null 专门模拟不符合契约的归属字段，验收页面的降级展示。
        return item.symbol === 'BTC_USDT' ? { ...item, matcher_instance: btcInstance } as InstrumentCatalogItem : item
      }) }
    },
  } })
  onTestFinished(() => m.wrapper.unmount())
  await vi.waitFor(() => expect(has(m.wrapper, 'catalog-card')).toBe(true))
  await vi.waitFor(() => expect(has(m.wrapper, 'catalog-loading')).toBe(false))
  await flushPromises()
  return m
}
const stub = (fn: (instance: string, id: string) => Promise<MatcherInstrumentsResponse>) => setApi({ ...useApi(), getMatcherInstruments: fn })
const firstMatcherButton = (w: W) => w.find('[data-testid="open-matcher-BTC_USDT"]')
const noIdButton = (w: W) => w.find('[data-testid="open-matcher-AVAX_USDT"]')

describe('合约页：撮合记录（只读）', () => {
  it('OpenAPI 样例存在且是预期形状', () => {
    expect(EXAMPLE.instance).toBe('1')
    expect(EXAMPLE.send.recent_answers[0]?.word).toBe('added')
  })

  it('已登记的行没有撮合记录按钮；其余行有', async () => {
    const { wrapper: w } = await open()
    expect(q(w, 'catalog-matcher-REG_USDT').find('button').exists()).toBe(false)
    expect(firstMatcherButton(w).exists()).toBe(true)
  })

  it('用真实响应样例：发送计数、应答词、成员记录、集合一致都原样显示；合约号取自公共合约表', async () => {
    const { wrapper: w } = await open(7)
    const calls: [string, string][] = []
    stub(async (instance, id) => {
      calls.push([instance, id])
      return EXAMPLE
    })
    await firstMatcherButton(w).trigger('click')
    await vi.waitFor(() => expect(calls.length).toBeGreaterThan(0))
    await flushPromises()
    expect(calls[0]).toEqual(['7', '1'])
    const body = document.body
    const text = (id: string) => body.querySelector(`[data-testid="${id}"]`)?.textContent?.trim()
    expect(text('matcher-send-queued')).toBe('1')
    expect(text('matcher-send-sent')).toBe('1')
    expect(text('matcher-send-answered')).toBe('1')
    expect(text('matcher-send-send_failed')).toBe('0')
    expect(text('matcher-answer-0')).toContain('added')
    expect(text('matcher-answer-0')).toContain('1048')
    expect(text('matcher-member-0')).toContain('added')
    expect(text('matcher-member-1')).toContain('1048')
    expect(text('matcher-digests')).toContain('一致')
  })

  it('目录缺少撮合实例：等待手填，重开后恢复目录值', async () => {
    const { wrapper: w } = await open(null)
    const getMatcherInstruments = vi.fn(async () => EXAMPLE)
    stub(getMatcherInstruments)
    await firstMatcherButton(w).trigger('click')
    await flushPromises()
    const input = () => document.body.querySelector<HTMLInputElement>('[data-testid="matcher-instance"] input')!
    expect(input().value).toBe('')
    expect(document.body.textContent).toContain('目录未提供撮合实例')
    expect(getMatcherInstruments).not.toHaveBeenCalled()
    input().value = '7'
    input().dispatchEvent(new Event('input'))
    document.body.querySelector<HTMLButtonElement>('[data-testid="matcher-load"]')!.click()
    await vi.waitFor(() => expect(getMatcherInstruments).toHaveBeenCalledExactlyOnceWith('7', '1'))
    document.body.querySelector('[data-testid="drawer-overlay"]')!.dispatchEvent(new MouseEvent('mousedown'))
    await flushPromises()
    await firstMatcherButton(w).trigger('click')
    await flushPromises()
    expect(input().value).toBe('')
    expect(getMatcherInstruments).toHaveBeenCalledTimes(1)
  })

  it('公共合约表没有合约号：不自动读取，提示手填；手填后点读取才请求', async () => {
    const { wrapper: w } = await open()
    const calls: [string, string][] = []
    stub(async (instance, id) => {
      calls.push([instance, id])
      return EXAMPLE
    })
    await noIdButton(w).trigger('click')
    await flushPromises()
    expect(calls).toEqual([])
    expect(document.body.textContent).toContain('目录读口不给合约号')
    await document.body.querySelector<HTMLButtonElement>('[data-testid="matcher-load"]')?.click()
    await flushPromises()
    expect(calls).toEqual([])
    expect(document.body.querySelector('[data-testid="matcher-error"]')?.textContent).toContain('必须是正整数')
    const idInput = document.body.querySelector<HTMLInputElement>('[data-testid="matcher-id"] input')
    if (idInput === null) throw new Error('no id input')
    idInput.value = '4'
    idInput.dispatchEvent(new Event('input'))
    await flushPromises()
    document.body.querySelector<HTMLButtonElement>('[data-testid="matcher-load"]')?.click()
    await vi.waitFor(() => expect(calls).toEqual([['1', '4']]))
  })

  it('页面不据应答词分支：任何应答词（含不认识的）都原样显示、不出错、不改变其它区块', async () => {
    const { wrapper: w } = await open()
    const odd: MatcherInstrumentsResponse = {
      ...EXAMPLE,
      send: { ...EXAMPLE.send, recent_answers: [{ instrument_id: '4', word: 'skipped:capacity_full', seq: '9', at_ms: '1795600000000' }, { instrument_id: '4', word: 'answer_timeout', at_ms: '1795600000001' }] },
      digests_agree: false,
    }
    stub(async () => odd)
    await firstMatcherButton(w).trigger('click')
    await vi.waitFor(() => expect(document.body.querySelector('[data-testid="matcher-answer-1"]')).not.toBeNull())
    const t = (id: string) => document.body.querySelector(`[data-testid="${id}"]`)?.textContent ?? ''
    expect(t('matcher-answer-0')).toContain('skipped:capacity_full')
    expect(t('matcher-answer-1')).toContain('answer_timeout')
    expect(t('matcher-digests')).toContain('不一致')
    expect(document.body.querySelector('[data-testid="matcher-error"]')).toBeNull()
  })

  it('答复表只显示正在看的合约：别的合约的答复被隐藏并给个数，每条标明合约；成员显示已知集合摘要', async () => {
    const { wrapper: w } = await open()
    const id = EXAMPLE.instrument_id
    const digest = 'ab'.repeat(32)
    const mixed: MatcherInstrumentsResponse = {
      ...EXAMPLE,
      send: { ...EXAMPLE.send, recent_answers: [{ instrument_id: '999', word: 'added', at_ms: '1795600000000' }, { instrument_id: id, word: 'known', at_ms: '1795600000001' }, { instrument_id: '998', word: 'added', at_ms: '1795600000002' }] },
      members_reachable: true,
      members: [{ member: '0', result: 'added', known_digest: digest }],
    }
    stub(async () => mixed)
    await firstMatcherButton(w).trigger('click')
    await vi.waitFor(() => expect(document.body.querySelector('[data-testid="matcher-answers"]')).not.toBeNull())
    const t = (tid: string) => document.body.querySelector(`[data-testid="${tid}"]`)?.textContent ?? ''
    expect(document.body.querySelectorAll('[data-testid^="matcher-answer-"]')).toHaveLength(1)
    expect(t('matcher-answer-0')).toContain('known')
    expect(t('matcher-answer-0')).toContain(`合约 ${id}`)
    expect(t('matcher-answers-others')).toContain('另有 2 条')
    expect(t('matcher-member-digest-0')).toContain(`${digest.slice(0, 12)}…`)
    expect(document.body.querySelector('[data-testid="matcher-member-digest-0"]')?.getAttribute('title')).toBe(digest)
  })

  it('成员读口读不到：说明「读不到不是错误」，不列成员', async () => {
    const { wrapper: w } = await open()
    stub(async () => ({ ...EXAMPLE, members_reachable: false, members: [] }))
    await firstMatcherButton(w).trigger('click')
    await vi.waitFor(() => expect(document.body.querySelector('[data-testid="matcher-members-unreachable"]')).not.toBeNull())
    expect(document.body.querySelector('[data-testid="matcher-members"]')).toBeNull()
  })

  it.each([
    ['不可达', () => new UnreachableError(), '不可达'],
    ['404 没有这个实例', () => err(404, 1017, 'unknown_matcher_instance'), '没有配置这个撮合实例'],
    ['503 没配撮合发送', () => err(503, 9001, 'unavailable'), '没有配置撮合发送'],
    ['403 无权限', () => err(403, 2014, 'forbidden'), '没有读取权限'],
  ])('读失败：%s 给具名说明', async (_n, mk, want) => {
    const { wrapper: w } = await open()
    stub(async () => {
      throw mk()
    })
    await firstMatcherButton(w).trigger('click')
    await vi.waitFor(() => expect(document.body.querySelector('[data-testid="matcher-error"]')).not.toBeNull())
    expect(document.body.querySelector('[data-testid="matcher-error"]')?.textContent).toContain(want)
  })
})
