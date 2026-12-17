<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'

// 将发送的请求摘要：方法、路径、体。不含令牌（令牌只在请求头里，由 http 层加）。价格金额一律是字符串，原样显示。
const props = defineProps<{ method: string; path: string; body: Record<string, unknown> }>()
const { t } = useI18n()
const json = computed(() => JSON.stringify(props.body, null, 2))
</script>

<template>
  <div
    class="req"
    data-testid="danger-request"
  >
    <div class="lab">
      {{ t('danger.request.title') }}
    </div>
    <div class="box mono">
      <div><span class="m">{{ method }}</span> {{ path }}</div>
      <pre class="body">{{ json }}</pre>
    </div>
    <small class="note">{{ t('danger.request.note') }}</small>
  </div>
</template>

<style scoped>
.lab {
  font-size: 12px;
  font-weight: 500;
  color: var(--muted);
  margin-bottom: 6px;
}
.box {
  margin: 0;
  padding: 10px 14px;
  border-radius: 12px;
  background: var(--surface-2);
  font-size: 12px;
  line-height: 18px;
  overflow-wrap: anywhere;
}
.body {
  margin: 0;
  font: inherit;
  white-space: pre-wrap;
}
.m {
  color: var(--primary);
  font-weight: 600;
}
.note {
  display: block;
  margin-top: 4px;
  color: var(--muted);
}
</style>
