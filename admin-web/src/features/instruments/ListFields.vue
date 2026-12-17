<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { Banner } from '../../shared/ui/index.ts'
import type { DangerousAction } from '../danger/useDangerousAction.ts'
import type { CatalogItem } from './catalogModel.ts'
import InstrumentRiskTabs from './InstrumentRiskTabs.vue'
import type { RiskSource } from './riskForm.ts'

// 上币对话框的表单项（fields-after 插槽）：高危告警＋目标合约（只读）＋这个合约的风险参数（四页签表单 InstrumentRiskTabs，mode='list'；docs/specs/listing-risk-params.md）。
// 风险参数预填自一个已上市合约（默认是目录表里第一个带参数的，可换来源或不预填），写明「以下取自 X，请按本合约核对」，操作员在上面改。
// 表单内容在 form.payload（risk、risk_scale、risk_source、risk_asset，见 riskForm.ts）；问题码来自页面的 extraCheck（action.extra，'risk:<字段>:<码>'）。键入确认＝合约名。
const props = defineProps<{ action: DangerousAction; disabled: boolean; sources: readonly RiskSource[]; item?: CatalogItem }>()
const { t } = useI18n()
const symbol = computed(() => (typeof props.action.form.payload['symbol'] === 'string' ? (props.action.form.payload['symbol'] as string) : ''))
</script>

<template>
  <Banner
    variant="error"
    class="full"
    data-testid="list-high-risk"
  >
    <strong>{{ t('instruments.catalog.warnList') }}</strong>
  </Banner>
  <div class="full">
    <span class="k">{{ t('instruments.catalog.fields.symbolListFixed') }}</span>
    <code
      class="sym"
      data-testid="list-symbol"
    >{{ symbol }}</code>
  </div>
  <h3 class="full h3">
    {{ t('instruments.catalog.risk.title') }}
  </h3>
  <InstrumentRiskTabs
    class="full"
    mode="list"
    :action="action"
    :disabled="disabled"
    :sources="sources"
    :item="item"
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
.sym {
  font-family: var(--font-mono);
}
.h3 {
  margin: 0;
  font-size: 15px;
}
</style>
