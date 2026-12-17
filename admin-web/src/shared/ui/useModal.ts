import { nextTick, onBeforeUnmount, watch, type Ref } from 'vue'

const FOCUSABLE =
  'a[href],button:not([disabled]),input:not([disabled]),select:not([disabled]),textarea:not([disabled]),[tabindex]:not([tabindex="-1"])'

// 模态层的焦点管理：打开时记住触发元素并把焦点移入，Tab 在层内循环，关闭后焦点归位。
export function useModal(open: Ref<boolean>, root: Ref<HTMLElement | null>, close: () => void) {
  let previous: HTMLElement | null = null

  function items(): HTMLElement[] {
    return root.value ? Array.from(root.value.querySelectorAll<HTMLElement>(FOCUSABLE)) : []
  }

  function restore() {
    previous?.focus()
    previous = null
  }

  watch(
    open,
    async (isOpen) => {
      if (isOpen) {
        previous = document.activeElement as HTMLElement | null
        await nextTick()
        const list = items()
        const target = list[0] ?? root.value
        target?.focus()
      } else if (previous) {
        await nextTick()
        restore()
      }
    },
    { immediate: true },
  )

  onBeforeUnmount(() => {
    if (open.value) restore()
  })

  function onKeydown(e: KeyboardEvent) {
    if (e.key === 'Escape') {
      e.stopPropagation()
      close()
      return
    }
    if (e.key !== 'Tab') return
    const list = items()
    if (list.length === 0) {
      e.preventDefault()
      root.value?.focus()
      return
    }
    const first = list[0]!
    const last = list[list.length - 1]!
    const active = document.activeElement
    if (e.shiftKey && (active === first || active === root.value)) {
      e.preventDefault()
      last.focus()
    } else if (!e.shiftKey && active === last) {
      e.preventDefault()
      first.focus()
    }
  }

  return { onKeydown }
}
