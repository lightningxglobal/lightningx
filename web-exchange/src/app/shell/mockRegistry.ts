// 开发用「模拟数据」标记的登记处：某个包打开了自己的模拟层，就在这里登记一条，应用外壳（MockBar）在顶栏下面
// 常驻显示一条细窄的提示。只给开发服务器用；登记方自己守住 `import.meta.env.DEV`，生产构建里整块被摇掉。
import { useSyncExternalStore, type ComponentType } from 'react'

export interface MockBadgeEntry {
  /** 登记名：同名再登记会替换。 */
  id: string
  /** 标记上的短文字与提示里的说明（函数：语言切换后重新取词）。 */
  title: () => string
  info: () => string
  /** 条上右侧的附加内容（如「模拟信箱」按钮）；自己持有对话框与订阅。 */
  Extra?: ComponentType
}

let entries: readonly MockBadgeEntry[] = []
const listeners = new Set<() => void>()

export function registerMockBadge(entry: MockBadgeEntry): () => void {
  entries = [...entries.filter((e) => e.id !== entry.id), entry]
  for (const l of listeners) l()
  return () => {
    entries = entries.filter((e) => e !== entry)
    for (const l of listeners) l()
  }
}

const subscribe = (fn: () => void): (() => void) => {
  listeners.add(fn)
  return () => { listeners.delete(fn) }
}

export function useMockBadges(): readonly MockBadgeEntry[] {
  return useSyncExternalStore(subscribe, () => entries, () => entries)
}
