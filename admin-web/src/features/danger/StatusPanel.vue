<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import type { GroupState, StateResponse } from '../../api/types.ts'
import { formatClock } from '../../shared/format/time.ts'
import type { DataSource } from '../../shared/refresh/dataSource.ts'
import AdminName from '../../shared/ui/AdminName.vue'
import { StatusPill, type PillStatus } from '../../shared/ui/index.ts'

// 状态面板：只显示有数据来源的内容，全部来自 state（每组 ready、halt、待办、audit_degraded），带取样时间。
// 读不到就写「当前状态读取失败」，不阻塞提交。
const props = defineProps<{ source: DataSource<StateResponse>; compact?: boolean }>()
const { t, locale } = useI18n()

const data = computed(() => props.source.data.value)
const failed = computed(() => props.source.lastError.value !== null)
const at = computed(() => props.source.lastSuccessAt.value)
const time = computed(() => (at.value === null ? '' : formatClock(at.value, locale.value)))

function pill(g: GroupState): { status: PillStatus; label: string } {
  if (g.status === 'unreachable') return { status: 'unreachable', label: t('danger.status.unreachable') }
  return g.ready === true ? { status: 'healthy', label: t('danger.status.ready') } : { status: 'unhealthy', label: t('danger.status.notReady') }
}
// 读不到或未就绪的组可能漏报停止，不说「未停止」。
function halt(g: GroupState): string {
  if (g.status !== 'ok' || g.ready !== true) return t('danger.status.haltUnknown')
  const h = g.trading_halt
  if (!h) return t('danger.status.haltNone')
  if (h.platform) return t('danger.status.haltPlatform')
  return t('danger.status.haltInstruments', { n: h.instruments.length > 0 ? h.instruments.length : h.count })
}
function service(g: GroupState): string {
  if (g.status !== 'ok' || g.service_open === undefined) return t('danger.status.serviceUnknown')
  return g.service_open ? t('danger.status.serviceOpen') : t('danger.status.serviceClosed')
}
</script>

<template>
  <div
    class="panel"
    :class="{ compact }"
    data-testid="danger-status"
    :data-failed="failed ? 'true' : 'false'"
  >
    <div class="lab">
      {{ t('danger.status.title') }}
      <span
        v-if="at !== null"
        class="at"
        data-testid="status-sampled"
      >{{ t('danger.status.sampledAt', { time }) }}</span>
    </div>
    <p
      v-if="failed"
      class="fail"
      role="status"
      data-testid="status-read-failed"
    >
      <span aria-hidden="true">▲ </span>{{ t('danger.status.readFailed') }}
      <template v-if="data">
        {{ t('danger.status.staleNote', { time }) }}
      </template>
      <template v-else>
        {{ t('danger.status.unreadableImpact') }}
      </template>
    </p>
    <p
      v-else-if="!data"
      class="muted"
    >
      {{ t('danger.status.loading') }}
    </p>
    <template v-if="data">
      <ul class="groups">
        <li
          v-for="g in data.groups"
          :key="g.group"
          :data-testid="`status-group-${g.group}`"
          :class="{ stale: failed }"
        >
          <b>{{ t('danger.status.group', { group: g.group }) }}</b>
          <StatusPill
            :status="pill(g).status"
            :label="pill(g).label"
          />
          <span data-field="halt">{{ halt(g) }}</span>
          <span
            v-if="g.trading_halt?.by && g.status === 'ok' && g.ready === true"
            data-field="halt-by"
          >{{ t('danger.status.haltBy', { by: '' }) }}<AdminName :value="g.trading_halt.by" /></span>
          <span data-field="service">{{ service(g) }}</span>
        </li>
      </ul>
      <p class="meta">
        <span data-testid="status-pending">{{ t('danger.status.pending', { n: data.pending.length }) }}</span>
        <span
          v-if="data.audit_degraded"
          class="bad"
          data-testid="status-audit"
        >▲ {{ t('danger.status.auditDegraded') }}</span>
      </p>
    </template>
  </div>
</template>

<style scoped>
.panel {
  border-radius: 12px;
  background: var(--surface-2);
  padding: 10px 16px;
}
.lab {
  font-size: 12px;
  font-weight: 500;
  color: var(--muted);
  margin-bottom: 6px;
}
.at {
  margin-left: 8px;
  font-weight: 400;
}
.groups {
  display: grid;
  gap: 6px;
  margin: 0;
  padding: 0;
  list-style: none;
}
.groups li {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 4px 14px;
  font-size: 14px;
}
.groups li.stale {
  opacity: 0.6;
}
.meta {
  display: flex;
  gap: 14px;
  margin: 8px 0 0;
  font-size: 13px;
  color: var(--text-2);
}
.fail {
  margin: 0 0 6px;
  color: var(--warn);
  font-size: 13px;
}
.muted {
  margin: 0;
  color: var(--muted);
}
.bad {
  color: var(--bad);
  font-weight: 600;
}
</style>
