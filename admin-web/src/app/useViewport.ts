import { onBeforeUnmount, onMounted, ref } from 'vue'

export type ViewportMode = 'wide' | 'mid' | 'narrow'

// ≥1280 常驻侧栏；768–1279 可折叠；<768 抽屉导航。没有 matchMedia（如 jsdom）时按 wide。
export function useViewport() {
  const mode = ref<ViewportMode>('wide')
  const supported = typeof window !== 'undefined' && typeof window.matchMedia === 'function'
  const wide = supported ? window.matchMedia('(min-width: 1280px)') : null
  const mid = supported ? window.matchMedia('(min-width: 768px)') : null

  function update() {
    mode.value = wide?.matches ? 'wide' : mid?.matches ? 'mid' : supported ? 'narrow' : 'wide'
  }
  onMounted(() => {
    update()
    wide?.addEventListener('change', update)
    mid?.addEventListener('change', update)
  })
  onBeforeUnmount(() => {
    wide?.removeEventListener('change', update)
    mid?.removeEventListener('change', update)
  })
  update()
  return { mode }
}
