// vitest 的全局准备：测试在固定的一种语言（英文）下跑，不依赖运行机器的语言设置（规划第 8 节）。
// 语言包同步给全，所以组件不会停在 Suspense 上；要测另一种语言的用例自己 `await i18n.changeLanguage('zh-Hant')`，
// 结束时切回来。
import type { ResourceKey } from 'i18next'
import { afterEach } from 'vitest'
import { i18n, initI18nSync, localePath, NAMESPACES } from '../shared/i18n'
import { LANGUAGES } from '../shared/prefs/prefs'

export const TEST_LANGUAGE = 'en'

const modules = import.meta.glob<{ default: ResourceKey }>(['../shared/i18n/locales/*/*.ts', '../features/*/locales/*.ts'], { eager: true })

const resources: Record<string, Record<string, ResourceKey>> = {}
for (const lng of LANGUAGES) {
  resources[lng] = {}
  for (const ns of NAMESPACES) {
    // localePath 是相对 shared/i18n/ 的；这里相对 test/
    const path = localePath(lng, ns).replace(/^\.\/locales\//, '../shared/i18n/locales/').replace(/^\.\.\/\.\.\/features\//, '../features/')
    const m = modules[path]
    if (m === undefined) throw new Error(`missing locale file ${lng}/${ns} (${path})`)
    ;(resources[lng] as Record<string, ResourceKey>)[ns] = m.default
  }
}

initI18nSync(TEST_LANGUAGE, resources)

afterEach(async () => {
  if (i18n.language !== TEST_LANGUAGE) await i18n.changeLanguage(TEST_LANGUAGE)
})

// 行为组件库（Radix）在 jsdom 里要的几样浏览器接口：jsdom 没有，补成空实现。只在有 DOM 的用例环境里补。
if (typeof window !== 'undefined') {
  class NoopResizeObserver {
    observe(): void {}
    unobserve(): void {}
    disconnect(): void {}
  }
  window.ResizeObserver ??= NoopResizeObserver as unknown as typeof ResizeObserver
  Element.prototype.hasPointerCapture ??= () => false
  Element.prototype.setPointerCapture ??= () => undefined
  Element.prototype.releasePointerCapture ??= () => undefined
  Element.prototype.scrollIntoView ??= () => undefined
}
