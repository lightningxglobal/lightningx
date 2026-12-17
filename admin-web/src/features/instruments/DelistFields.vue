<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { RouterLink } from 'vue-router'
import { Banner, Select } from '../../shared/ui/index.ts'
import type { DangerousAction } from '../danger/useDangerousAction.ts'
import { DELIST_MODES } from './listForm.ts'

// 下币对话框的表单项（fields-after 插槽）：高危告警、目标合约（只读）、下币步骤（封闭集合：delisting 下币登记，默认；delisted 完成摘牌）、
// 有序提示（delisting → 仅平仓 → 摘牌结算价 → delisted）、下币顺序引导：两个链接带该合约打开「交易控制」「价格与结算」对应的表单（预填、不自动执行）。
const props = defineProps<{ action: DangerousAction; disabled: boolean }>()
const { t } = useI18n()
const payload = props.action.form.payload
const symbol = computed(() => (typeof payload['symbol'] === 'string' ? (payload['symbol'] as string) : ''))
const mode = computed({
  get: () => (typeof payload['mode'] === 'string' ? (payload['mode'] as string) : ''),
  set: (v: string) => {
    payload['mode'] = v
  },
})
const modeOptions = DELIST_MODES.map((m) => ({ value: m, label: t(`instruments.catalog.fields.modes.${m}`) }))
const modeError = computed(() => {
  const c = props.action.extra.value.find((x) => x === 'mode_invalid')
  return c ? t(`writeForm.errors.${c}`) : undefined
})
const q = (open: string) => ({ instrument: symbol.value, open })
</script>

<template>
  <Banner
    variant="error"
    class="full"
    data-testid="delist-high-risk"
  >
    <strong>{{ t('instruments.catalog.warnDelist') }}</strong>
  </Banner>
  <div class="full">
    <span class="k">{{ t('instruments.catalog.fields.symbolFixed') }}</span>
    <code
      class="sym"
      data-testid="delist-symbol"
    >{{ symbol }}</code>
  </div>
  <Select
    v-model="mode"
    :label="t('instruments.catalog.fields.mode')"
    :options="modeOptions"
    :hint="t('instruments.catalog.fields.modeHint')"
    :error="modeError"
    :disabled="disabled"
    data-testid="field-delist-mode"
  />
  <Banner
    v-if="mode === 'delisted'"
    variant="warn"
    class="full"
    data-testid="delist-final-unsupported"
  >
    {{ t('instruments.catalog.finalDelistUnsupported') }}
  </Banner>
  <p
    class="full order"
    data-testid="delist-order-hint"
  >
    {{ t('instruments.catalog.guide.order') }}
  </p>
  <Banner
    variant="warn"
    class="full"
    data-testid="delist-guide"
  >
    <strong>{{ t('instruments.catalog.guide.title') }}</strong>
    <p class="body">
      {{ t('instruments.catalog.guide.body') }}
    </p>
    <ul class="links">
      <li>
        <RouterLink
          :to="{ path: '/trading', query: q('closeOnly') }"
          data-testid="delist-link-closeonly"
        >
          {{ t('instruments.catalog.guide.closeOnly', { symbol }) }}
        </RouterLink>
      </li>
      <li>
        <RouterLink
          :to="{ path: '/pricing', query: q('setSettlement') }"
          data-testid="delist-link-settlement"
        >
          {{ t('instruments.catalog.guide.settle', { symbol }) }}
        </RouterLink>
      </li>
    </ul>
  </Banner>
</template>

<style scoped>
.full {
  grid-column: 1 / -1;
}
.k {
  color: var(--text-2);
  margin-right: var(--sp-2);
}
.sym {
  font-family: var(--font-mono);
  font-weight: var(--fw-semibold);
}
.order {
  margin: 0;
  color: var(--text-2);
  font-size: 13px;
}
.body {
  margin: var(--sp-1) 0;
}
.links {
  margin: 0;
  padding-left: 18px;
}
</style>
