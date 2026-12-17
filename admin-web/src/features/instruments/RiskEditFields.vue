<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { Banner } from '../../shared/ui/index.ts'
import type { DangerousAction } from '../danger/useDangerousAction.ts'
import type { CatalogItem } from './catalogModel.ts'
import InstrumentRiskTabs from './InstrumentRiskTabs.vue'

// 「修改风险参数」对话框的表单项（fields-after 插槽）：高危告警＋目标合约与当前修订（只读）＋四页签表单（mode='edit'，只有资金费页可改）。
// 目标合约与修订号取自打开时冻结的 form.payload（symbol、revision）；请求体的 base_revision 就是它。
const props = defineProps<{ action: DangerousAction; disabled: boolean; item?: CatalogItem; canUpdateParams: boolean }>()
const emit = defineEmits<{ 'open-update': [symbol: string] }>()
const { t } = useI18n()
const str = (k: string): string => (typeof props.action.form.payload[k] === 'string' ? (props.action.form.payload[k] as string) : '')
const symbol = computed(() => str('symbol'))
</script>

<template>
  <Banner
    variant="error"
    class="full"
    data-testid="risk-edit-high-risk"
  >
    <strong>{{ t('instruments.catalog.risk.edit.warn') }}</strong>
  </Banner>
  <div class="full">
    <span class="k">{{ t('instruments.catalog.update.target') }}</span>
    <code
      class="sym"
      data-testid="risk-edit-symbol"
    >{{ symbol }}</code>
    <span class="k gap">{{ t('instruments.catalog.update.revision') }}</span>
    <code
      class="sym"
      data-testid="risk-edit-revision"
    >{{ str('revision') }}</code>
  </div>
  <InstrumentRiskTabs
    class="full"
    mode="edit"
    :action="action"
    :disabled="disabled"
    :sources="[]"
    :item="item"
    :can-update-params="canUpdateParams"
    @open-update="emit('open-update', symbol)"
  />
</template>

<style scoped>
.full {
  grid-column: 1 / -1;
}
.k {
  margin-right: var(--sp-2);
  color: var(--text-2);
}
.gap {
  margin-left: var(--sp-4);
}
.sym {
  font-family: var(--font-mono);
}
</style>
