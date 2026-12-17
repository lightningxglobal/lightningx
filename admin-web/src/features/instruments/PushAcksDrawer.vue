<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { ApiError, UnreachableError } from '../../api/client.ts'
import type { InstrumentEndpointAcksResponse } from '../../api/generated/adminApi.ts'
import { useApi } from '../../api/index.ts'
import { formatInstant } from '../../shared/format/time.ts'
import { Button, Drawer, EmptyState, Skeleton } from '../../shared/ui/index.ts'
import { releaseText, safeText } from './pushModel.ts'

// 一个端点最近的确认记录（GET …/{name}/acks，新的在前，只读）：只有「已采用／跳过」的结果变化才落一条，心跳本身不落库。
const props = defineProps<{ name: string | null }>()
const emit = defineEmits<{ close: [] }>()
const { t, locale } = useI18n()

const open = computed({
  get: () => props.name !== null,
  set: (v: boolean) => {
    if (!v) emit('close')
  },
})
const data = ref<InstrumentEndpointAcksResponse | null>(null)
const failure = ref<'none' | 'unreachable' | 'forbidden' | 'not_found' | 'other'>('none')
const loading = ref(false)
let seq = 0

async function load(name: string): Promise<void> {
  const mine = ++seq
  loading.value = true
  failure.value = 'none'
  data.value = null
  try {
    const r = await useApi().listInstrumentEndpointAcks(name, 50)
    if (mine === seq) data.value = r
  } catch (e) {
    if (mine !== seq) return
    if (e instanceof UnreachableError) failure.value = 'unreachable'
    else if (e instanceof ApiError) failure.value = e.status === 404 ? 'not_found' : e.status === 403 ? 'forbidden' : 'other'
    else failure.value = 'other'
  } finally {
    if (mine === seq) loading.value = false
  }
}
watch(
  () => props.name,
  (n) => {
    if (n !== null) void load(n)
    else seq++
  },
  { immediate: true },
)
const rows = computed(() => data.value?.items ?? [])
const dash = '—'
</script>

<template>
  <Drawer
    v-model="open"
    :title="t('instruments.push.acks.title', { name: name ?? '' })"
  >
    <div data-testid="push-acks">
      <p class="muted">
        {{ t('instruments.push.acks.desc') }}
      </p>
      <Skeleton
        v-if="loading"
        :lines="3"
        height="28px"
        :label="t('app.loading')"
        data-testid="push-acks-loading"
      />
      <EmptyState
        v-else-if="failure !== 'none'"
        :title="t('instruments.push.acks.errorTitle')"
        :description="t(`instruments.push.acks.failure.${failure}`)"
        data-testid="push-acks-error"
      >
        <template #actions>
          <Button
            v-if="name !== null"
            @click="load(name)"
          >
            {{ t('market.retry') }}
          </Button>
        </template>
      </EmptyState>
      <p
        v-else-if="data?.status === 'not_configured'"
        data-testid="push-acks-not-configured"
      >
        {{ t('instruments.push.acks.notConfigured') }}
      </p>
      <p
        v-else-if="data?.status === 'unknown'"
        data-testid="push-acks-unknown"
      >
        {{ t('instruments.push.acks.unknown') }}
      </p>
      <p
        v-else-if="rows.length === 0"
        data-testid="push-acks-empty"
      >
        {{ t('instruments.push.acks.empty') }}
      </p>
      <table
        v-else
        class="tbl"
        data-testid="push-acks-table"
      >
        <caption class="sr">
          {{ t('instruments.push.acks.title', { name: name ?? '' }) }}
        </caption>
        <thead>
          <tr>
            <th scope="col">
              {{ t('instruments.push.acks.columns.at') }}
            </th>
            <th scope="col">
              {{ t('instruments.push.acks.columns.release') }}
            </th>
            <th scope="col">
              {{ t('instruments.push.acks.columns.outcome') }}
            </th>
            <th scope="col">
              {{ t('instruments.push.acks.columns.reason') }}
            </th>
          </tr>
        </thead>
        <tbody>
          <tr
            v-for="(r, i) in rows"
            :key="i"
            :data-testid="`push-ack-row-${i}`"
          >
            <td class="nb">
              {{ r.at ? formatInstant(r.at, locale) : dash }}
            </td>
            <td class="nb">
              {{ releaseText(r.release_id, r.hash_prefix) ?? dash }}
            </td>
            <td>
              {{ r.outcome === 'adopted' || r.outcome === 'skipped' ? t(`instruments.push.outcome.${r.outcome}`) : t('instruments.push.outcome.other') }}
            </td>
            <td>{{ r.reason ? safeText(r.reason) : dash }}</td>
          </tr>
        </tbody>
      </table>
    </div>
  </Drawer>
</template>

<style scoped>
.muted {
  color: var(--muted);
}
.tbl {
  width: 100%;
  border-collapse: separate;
  border-spacing: 0;
  font-size: 13px;
  line-height: 20px;
}
th {
  text-align: left;
  font-weight: 600;
  background: var(--surface-2);
  color: var(--text-2);
  padding: 0 12px;
  height: 36px;
  border-bottom: 1px solid var(--border);
  white-space: nowrap;
}
td {
  padding: 4px 12px;
  border-bottom: 1px solid var(--border);
}
.nb {
  white-space: nowrap;
  font-family: var(--font-mono);
}
.sr {
  position: absolute;
  width: 1px;
  height: 1px;
  overflow: hidden;
  clip-path: inset(50%);
}
</style>
