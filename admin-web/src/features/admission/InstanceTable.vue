<script setup lang="ts">
import { onMounted, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { useSessionStore } from '../../stores/session.ts'
import { ADMIN_BASE, requestJson } from '../../api/http.ts'
import { Button } from '../../shared/ui/index.ts'

interface Sample {
  kind: string
  instance: string
  status: string
  version?: number
  received_at?: string
  loaded_at?: number
  refreshed_at?: number
  denied_ip?: number
  denied_10s?: number
  denied_60s?: number
}
const { locale } = useI18n()
const session = useSessionStore()
const report = ref<{ version: number; items: Sample[] }>()
const failed = ref(false)
const busy = ref(false)
const time = (n?: number) => n ? new Date(n * 1000).toLocaleString() : '—'
async function reload() {
  if (busy.value) return
  busy.value = true
  try {
    report.value = await requestJson('GET', ADMIN_BASE + '/admission/instances', {}, undefined) as typeof report.value
    failed.value = false
  } catch (e) {
    failed.value = true
    session.handleApiError(e)
  } finally { busy.value = false }
}
onMounted(reload)
</script>

<template>
  <section data-testid="admission-instances">
    <Button
      :disabled="busy"
      @click="reload"
    >
      {{ locale.startsWith('zh') ? '刷新实例' : 'Refresh instances' }}
    </Button>
    <span v-if="failed || !report?.items.length">{{ locale.startsWith('zh') ? '当前状态未知' : 'Current status unknown' }}</span>
    <table v-if="report?.items.length">
      <caption>{{ locale.startsWith('zh') ? '目标版本 · 最近一次上报（拒绝数按 30 秒采样）' : 'Target version · latest report (30s refusal counts)' }} · v{{ report.version }}</caption>
      <thead>
        <tr>
          <th
            v-for="title in (locale.startsWith('zh') ? ['实例','状态','版本','加载','刷新','上报','IP 拒绝','10s 拒绝','60s 拒绝'] : ['Instance','Status','Version','Loaded','Refreshed','Reported','IP denied','10s denied','60s denied'])"
            :key="title"
          >
            {{ title }}
          </th>
        </tr>
      </thead>
      <tbody>
        <tr
          v-for="r in report.items"
          :key="r.kind + ':' + r.instance"
        >
          <td>{{ r.kind }} · {{ r.instance }}</td>
          <td>{{ failed ? 'stale' : r.status }}</td>
          <td>{{ r.version ?? '—' }}</td>
          <td>{{ time(r.loaded_at) }}</td>
          <td>{{ time(r.refreshed_at) }}</td>
          <td>{{ r.received_at ? new Date(r.received_at).toLocaleString() : '—' }}</td>
          <td>{{ r.denied_ip ?? '—' }}</td>
          <td>{{ r.denied_10s ?? '—' }}</td>
          <td>{{ r.denied_60s ?? '—' }}</td>
        </tr>
      </tbody>
    </table>
  </section>
</template>

<style scoped>
section { overflow: auto; margin: 16px 0; }
table { width: 100%; text-align: left; }
th, td, caption { padding: 8px; border-bottom: 1px solid var(--border-strong); }
</style>
