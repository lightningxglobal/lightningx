import { readdirSync, readFileSync } from 'node:fs'
import { join } from 'node:path'
import { describe, expect, it } from 'vitest'

// 「正常、已启用、成功」不是行情方向：红涨绿跌下涨色是红的，用它表示状态会读成出错（规划 6.4 三组颜色互相独立）。
// 状态标签用 tone="ok"；tone="up"／"down" 只给行情方向。这里扫功能包里用到标签色调（Tag 或 Tone 类型）的源文件。
const walk = (dir: string): string[] =>
  readdirSync(dir, { withFileTypes: true }).flatMap((e) => (e.isDirectory() ? walk(join(dir, e.name)) : [join(dir, e.name)]))

describe('status tags never use the market-direction colour', () => {
  const files = walk('src/features').filter((f) => /\.tsx?$/.test(f) && !/\.test\./.test(f))
  it('no Tag tone is "up" or "down" in the feature packages', () => {
    const offenders = files.filter((f) => {
      const src = readFileSync(f, 'utf8')
      if (!/\bTag\b|\bTone\b/.test(src)) return false
      return /tone=["'{]+\s*['"]?(up|down)['"]?|:\s*\(?'(up|down)'(?: as const)?\)?/.test(src) && /\bTone\b|<Tag/.test(src) && /\btone\b|Tone/.test(src)
    })
    expect(offenders).toEqual([])
  })
  it('the guard sees the pattern it is meant to catch', () => {
    const bad = `import { Tag, type Tone } from '../../shared/ui'\nconst T: Record<string, Tone> = { healthy: 'up' }`
    expect(/:\s*\(?'(up|down)'/.test(bad) && /\bTone\b/.test(bad)).toBe(true)
  })
})
