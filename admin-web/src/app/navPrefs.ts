import { ref } from 'vue'

// 分组展开状态存 localStorage（读写都 try/catch；丢失不影响功能）。只存被收起的分组键。
export const NAV_STORAGE_KEY = 'admin-web.nav'

function read(): string[] {
  try {
    const raw = window.localStorage.getItem(NAV_STORAGE_KEY)
    const v: unknown = raw ? JSON.parse(raw) : []
    return Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : []
  } catch {
    return []
  }
}

function write(list: string[]): void {
  try {
    window.localStorage.setItem(NAV_STORAGE_KEY, JSON.stringify(list))
  } catch {
    // 存储不可用：只在本次页面生效。
  }
}

export function useNavPrefs() {
  const collapsed = ref<string[]>(read())
  function isCollapsed(key: string): boolean {
    return collapsed.value.includes(key)
  }
  function toggle(key: string): void {
    collapsed.value = isCollapsed(key) ? collapsed.value.filter((k) => k !== key) : [...collapsed.value, key]
    write(collapsed.value)
  }
  return { isCollapsed, toggle }
}
