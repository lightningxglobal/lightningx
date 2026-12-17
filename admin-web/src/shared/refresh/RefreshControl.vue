<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { Button, Select } from '../ui/index.ts'
import { formatClock } from '../format/time.ts'
import type { DataSource } from './dataSource.ts'
import { parseDurationMs } from './parseDuration.ts'
import { refreshErrorText } from './errorText.ts'

// reason：调用方给的具名失败原因（如「行情统计未部署」），给了就替换通用的错误文字。
const props = defineProps<{ source: DataSource<unknown>; reason?: string }>()
const { t, locale } = useI18n()

const STEPS = [5_000, 10_000, 30_000, 60_000]
const options = computed(() => {
  const set = new Set<number>([props.source.minIntervalMs, props.source.intervalMs.value, ...STEPS])
  return [...set]
    .filter((ms) => ms >= props.source.minIntervalMs)
    .sort((a, b) => a - b)
    .map((ms) => ({ value: String(ms), label: t('refresh.seconds', { n: ms / 1000 }) }))
})
const interval = computed({
  get: () => String(props.source.intervalMs.value),
  set: (v: string) => {
    const ms = parseDurationMs(v)
    if (ms !== null) props.source.setIntervalMs(ms)
  },
})

const statusText = computed(() => (props.source.refreshing.value ? t('refresh.refreshing') : t(`refresh.status.${props.source.status.value}`)))
const successText = computed(() => {
  const at = props.source.lastSuccessAt.value
  return at === null ? t('refresh.neverSucceeded') : t('refresh.lastSuccess', { time: formatClock(at, locale.value) })
})
const errorText = computed(() => {
  const e = props.source.lastError.value
  return e ? t('refresh.reason', { reason: props.reason || refreshErrorText(t, e) }) : ''
})
</script>

<template>
  <div
    class="rc"
    role="group"
    :aria-label="t('refresh.label')"
    data-testid="refresh-control"
  >
    <span
      class="st"
      :class="`s-${source.status.value}`"
      data-testid="refresh-status"
    >{{ statusText }}</span>
    <span
      class="when"
      data-testid="refresh-last"
    >{{ successText }}</span>
    <span
      v-if="errorText"
      class="err"
      data-testid="refresh-error"
    >{{ errorText }}</span>
    <Select
      v-model="interval"
      :label="t('refresh.interval')"
      :options="options"
      data-testid="refresh-interval"
    />
    <Button
      data-testid="refresh-pause"
      @click="source.setPaused(!source.paused.value)"
    >
      {{ source.paused.value ? t('refresh.resume') : t('refresh.pause') }}
    </Button>
    <Button
      :loading="source.refreshing.value"
      data-testid="refresh-now"
      @click="source.refresh()"
    >
      {{ t('refresh.refreshNow') }}
    </Button>
  </div>
</template>

<style scoped>
.rc {
  display: flex;
  flex-wrap: wrap;
  align-items: flex-end;
  gap: var(--sp-3);
  font-size: var(--fs-table);
}
.st {
  font-weight: 600;
}
.s-failed {
  color: var(--bad);
}
.s-paused {
  color: var(--muted);
}
.when {
  color: var(--text-2);
}
.err {
  color: var(--bad);
}
</style>
