<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { formatClock } from '../shared/format/time.ts'
import { summarize, useStateSource } from '../features/overview/useStateSource.ts'
import { countHealth } from '../features/subsystems/health.ts'
import { useSubsystemsSource } from '../features/subsystems/useSubsystemsSource.ts'
import { useSessionStore } from '../stores/session.ts'

const { t, locale } = useI18n()
const session = useSessionStore()
// 没有 state.read 权限就不订阅（后台会回 2014），状态条显示「尚无数据」。
const canRead = session.has('state.read')
const source = canRead ? useStateSource() : null
const subs = canRead ? useSubsystemsSource() : null

type Tone = 'ok' | 'warn' | 'bad' | 'grey'
interface Chip {
  key: string
  tone: Tone
  icon: string
  text: string
  strong?: boolean // 迟到：红底胶囊
  optional?: boolean // 窄屏隐藏
}
// 只显示有数据的项：今天的真实数据只有风控组就绪、停止、迟到、审计降级与上次成功时间；
// 健康／异常／不可达／过期等子系统计数要等 dashboardd，没有数据就整体不出现，不编数字。
const view = computed<{ tone: Tone; chips: Chip[] }>(() => {
  const s = source
  const one = (icon: string, text: string): { tone: Tone; chips: Chip[] } => ({ tone: 'grey', chips: [{ key: 'only', tone: 'grey', icon, text }] })
  if (!s) return one('┄', t('globalStatus.none'))
  const err = s.lastError.value
  if (err?.kind === 'forbidden') return one('┄', t('globalStatus.forbidden'))
  if (err) return one('◌', t('globalStatus.lost')) // 失败时不显示陈旧的「就绪」
  const d = s.data.value
  if (!d) return one('┄', t('globalStatus.none'))
  const sum = summarize(d)
  const notReady = sum.ready < sum.total
  const chips: Chip[] = [
    { key: 'groups', tone: notReady ? 'bad' : 'ok', icon: notReady ? '▲' : '●', text: t('globalStatus.groups', { ready: sum.ready, total: sum.total }) },
  ]
  if (sum.anyHalt) chips.push({ key: 'halt', tone: 'warn', icon: '▲', text: sum.platformHalt ? t('globalStatus.halt') : t('globalStatus.haltPartial') })
  if (sum.late > 0) chips.push({ key: 'late', tone: 'bad', icon: '✕', text: t('globalStatus.late', { n: sum.late }), strong: true })
  if (sum.auditDegraded) chips.push({ key: 'audit', tone: 'bad', icon: '▲', text: t('globalStatus.audit') })
  // 子系统健康：只统计已配置且探测到的；列表读失败时不显示（不拿旧数据说话，也不编数字）。
  const list = subs && subs.lastError.value === null ? subs.data.value : null
  const hc = list ? countHealth(list.subsystems) : null
  if (hc && hc.down > 0) chips.push({ key: 'subDown', tone: 'bad', icon: '✕', text: t('globalStatus.subDown', { n: hc.down }) })
  if (hc && hc.degraded > 0) chips.push({ key: 'subDegraded', tone: 'warn', icon: '▲', text: t('globalStatus.subDegraded', { n: hc.degraded }), optional: true }) // 降级只是警示：窄屏收起，不挤成两行；不可用（红）任何宽度都显示
  const at = s.lastSuccessAt.value
  if (at !== null) chips.push({ key: 'asOf', tone: 'grey', icon: '', text: t('globalStatus.asOf', { time: formatClock(at, locale.value) }), optional: true })
  // 按严重度排序（bad 类在前，其次 warn，最后 ok／灰），同级保持原顺序：窄屏换行时最严重的永远在最前。
  const RANK: Record<Tone, number> = { bad: 0, warn: 1, ok: 2, grey: 3 }
  chips.sort((a, b) => RANK[a.tone] - RANK[b.tone])
  const bad = sum.late > 0 || sum.auditDegraded || notReady || (hc?.down ?? 0) > 0
  // 红：迟到、审计降级、有组未就绪；任一组有停止（平台级或个别合约）是警示色（warn），不是故障红。
  const tone: Tone = bad ? 'bad' : sum.anyHalt || (hc?.degraded ?? 0) > 0 ? 'warn' : 'ok'
  return { tone, chips }
})
</script>

<template>
  <RouterLink
    to="/"
    class="strip"
    role="status"
    :aria-label="t('top.statusLabel')"
    :title="`${t('globalStatus.goOverview')}（${t('visibility.onlyVisible')}）`"
    data-testid="global-status"
    :data-tone="view.tone"
  >
    <span
      v-for="c in view.chips"
      :key="c.key"
      class="chip"
      :class="[`t-${c.tone}`, { strong: c.strong, opt: c.optional }]"
    >
      <span
        v-if="c.icon"
        aria-hidden="true"
      >{{ c.icon }}</span>
      {{ c.text }}
    </span>
  </RouterLink>
</template>

<style scoped>
.strip {
  display: flex;
  flex-wrap: wrap; /* 放不下就在条内换行：任何 bad 类 chip 在任何宽度都可见，不裁、不折叠 */
  align-items: center;
  gap: 2px;
  min-width: 0;
  min-height: 36px;
  padding: 2px 6px;
  font-size: var(--fs-table);
  text-decoration: none;
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: 18px;
}
.chip {
  display: flex;
  align-items: center;
  gap: 5px;
  height: 26px;
  padding: 0 10px;
  white-space: nowrap;
  border-radius: var(--radius-pill);
}
.t-ok {
  color: var(--ok);
}
.t-warn {
  color: var(--warn);
  font-weight: var(--fw-semibold);
}
.t-bad {
  color: var(--bad);
}
.t-grey {
  color: var(--muted);
}
.strong {
  background: var(--bad-bg);
  font-weight: var(--fw-semibold);
}
@media (max-width: 767px) {
  .opt {
    display: none;
  }
  .chip {
    padding: 0 6px;
    font-size: var(--fs-caption);
  }
}
</style>