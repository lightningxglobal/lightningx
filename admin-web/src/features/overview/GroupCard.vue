<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import type { GroupState } from '../../api/types.ts'
import { Card, StatusPill } from '../../shared/ui/index.ts'
import AdminName from '../../shared/ui/AdminName.vue'
import { fillPercent, subDecimal } from './decimal.ts'

const props = defineProps<{ group: GroupState; contractNames: ReadonlyMap<string, string> }>()
const { t } = useI18n()
const g = computed(() => props.group)

const pill = computed<{ status: 'healthy' | 'unhealthy' | 'unreachable'; label: string }>(() => {
  if (g.value.status === 'unreachable') return { status: 'unreachable', label: t('overview.pillUnreachable') }
  return g.value.ready === true
    ? { status: 'healthy', label: t('overview.pillReady') }
    : { status: 'unhealthy', label: t('overview.pillNotReady') }
})
// 落后量＝日志末尾 − 已应用（十进制字符串精确相减）；任一项读不到就显示「—」，不编。
const hasSeq = computed(() => g.value.applied_seq !== undefined || g.value.journal_end !== undefined)
const lag = computed(() => subDecimal(g.value.journal_end, g.value.applied_seq))
const fill = computed(() => fillPercent(g.value.applied_seq, g.value.journal_end))
function contractName(id: string): string {
  return props.contractNames.get(id) || t('overview.fields.haltInstrumentId', { id })
}
function yesNo(b: boolean): string {
  return b ? t('overview.yes') : t('overview.no')
}
</script>

<template>
  <Card pad="lg">
    <div class="gh">
      <h3>{{ t('overview.groupTitle', { group: g.group }) }}</h3>
      <StatusPill
        class="pill"
        :status="pill.status"
        :label="pill.label"
      />
    </div>
    <p
      v-if="g.status === 'unreachable'"
      class="muted"
    >
      {{ t('overview.unreachableNote') }}
    </p>
    <template v-else>
      <div
        v-if="hasSeq"
        class="lag"
        data-testid="lag"
      >
        <div class="lag-row">
          <span>{{ t('overview.lagLabel') }}</span>
          <span
            class="mono"
            :class="{ behind: lag !== null && lag !== '0' }"
            data-testid="lag-value"
          >{{ t('overview.lag', { n: lag ?? '—' }) }}</span>
        </div>
        <div
          v-if="fill !== null"
          class="bar"
          aria-hidden="true"
        >
          <i
            :class="{ w: lag !== '0' }"
            :style="{ width: `${fill}%` }"
          />
        </div>
      </div>
      <div class="kv">
        <div v-if="g.state !== undefined">
          <small>{{ t('overview.fields.state') }}</small>
          <b
            class="mono"
            data-testid="field-state"
          >{{ g.state }}</b>
        </div>
        <div v-if="g.service_open !== undefined">
          <small>{{ t('overview.fields.serviceOpen') }}</small>
          <b>{{ yesNo(g.service_open) }}</b>
        </div>
        <div v-if="g.applied_seq">
          <small>{{ t('overview.fields.appliedSeq') }}</small>
          <b class="mono">{{ g.applied_seq }}</b>
        </div>
        <div v-if="g.journal_end">
          <small>{{ t('overview.fields.journalEnd') }}</small>
          <b class="mono">{{ g.journal_end }}</b>
        </div>
      </div>
      <dl class="dl">
        <template v-if="g.reason">
          <dt>{{ t('overview.fields.reason') }}</dt>
          <dd class="mono">
            {{ g.reason }}
          </dd>
        </template>
        <template v-if="g.opened_by">
          <dt>{{ t('overview.fields.openedBy') }}</dt>
          <dd class="mono">
            <AdminName :value="g.opened_by" />
          </dd>
        </template>
        <template v-if="g.incarnation">
          <dt>{{ t('overview.fields.incarnation') }}</dt>
          <dd class="mono">
            {{ g.incarnation }}
          </dd>
        </template>
        <template v-if="g.group_seq">
          <dt>{{ t('overview.fields.groupSeq') }}</dt>
          <dd class="mono">
            {{ g.group_seq }}
          </dd>
        </template>
        <template v-if="g.trading_halt">
          <dt>{{ t('overview.fields.halt') }}</dt>
          <dd
            class="halt"
            :data-testid="`halt-${g.group}`"
          >
            {{ t('overview.fields.haltPlatform') }}：{{ yesNo(g.trading_halt.platform) }}；
            {{ t('overview.fields.haltCount', { n: g.trading_halt.count }) }}<template v-if="g.trading_halt.instruments.length > 0">
              {{ ' · ' }}<span class="mono">{{ g.trading_halt.instruments.map(contractName).join(', ') }}</span>
            </template>
            <template v-if="g.trading_halt.overflow">
              {{ t('overview.truncated') }}
            </template>
            <template v-if="g.trading_halt.scope">
              ；{{ t('overview.fields.haltScope') }}：<span class="mono">{{ g.trading_halt.scope === 'all' ? t('overview.fields.haltScopePlatform') : contractName(g.trading_halt.scope) }}</span>
            </template>
            ；{{ t('overview.fields.haltGen') }}：<span class="mono">{{ g.trading_halt.gen }}</span>
            <template v-if="g.trading_halt.by">
              ；{{ t('overview.fields.haltBy') }}：<span class="mono"><AdminName :value="g.trading_halt.by" /></span>
            </template>
            <template v-if="g.trading_halt.ref">
              ；{{ t('overview.fields.haltRef') }}：<span class="mono"><AdminName :value="g.trading_halt.ref" /></span>
            </template>
          </dd>
        </template>
        <template v-if="g.liquidation_paused">
          <dt>{{ t('overview.fields.paused') }}</dt>
          <dd :data-testid="`paused-${g.group}`">
            {{ t('overview.fields.pausedPools') }}：<span class="mono">{{ g.liquidation_paused.pools }}</span>
            <template v-if="g.liquidation_paused.instruments?.length">
              ；{{ t('overview.fields.pausedInstruments') }}：<span class="mono">{{ g.liquidation_paused.instruments.join(', ') }}</span>
            </template>
            <template v-if="g.liquidation_paused.more">
              {{ t('overview.truncated') }}
            </template>
          </dd>
        </template>
      </dl>
    </template>
  </Card>
</template>

<style scoped>
.gh {
  display: flex;
  align-items: center;
  gap: var(--sp-3);
  margin-bottom: var(--sp-5);
}
.gh h3 {
  margin: 0;
  font-size: 18px;
  font-weight: var(--fw-semibold);
}
.pill {
  margin-left: auto;
}
.muted {
  color: var(--muted);
}
.mono {
  font-family: var(--font-mono);
}
.lag {
  margin-bottom: var(--sp-5);
}
.lag-row {
  display: flex;
  justify-content: space-between;
  margin-bottom: var(--sp-2);
  font-size: var(--fs-table);
  color: var(--text-2);
}
.behind {
  color: var(--warn);
  font-weight: var(--fw-semibold);
}
.bar {
  height: 8px;
  overflow: hidden;
  border-radius: 4px;
  background: var(--surface-2);
}
.bar i {
  display: block;
  height: 100%;
  border-radius: 4px;
  background: var(--ok);
}
.bar i.w {
  background: var(--warn);
}
.kv {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(110px, 1fr));
  gap: var(--sp-4);
}
.kv small {
  display: block;
  margin-bottom: var(--sp-1);
  font-size: var(--fs-caption);
  line-height: var(--lh-caption);
  color: var(--muted);
}
.kv b {
  font-size: var(--fs-h3);
  line-height: var(--lh-h3);
  font-weight: var(--fw-semibold);
  font-variant-numeric: tabular-nums;
  overflow-wrap: anywhere;
}
.dl {
  display: grid;
  grid-template-columns: max-content 1fr;
  gap: var(--sp-1) var(--sp-3);
  margin: var(--sp-4) 0 0;
}
.dl:empty {
  display: none;
}
.dl dt {
  color: var(--text-2);
}
.dl dd {
  margin: 0;
  overflow-wrap: anywhere;
}
</style>
