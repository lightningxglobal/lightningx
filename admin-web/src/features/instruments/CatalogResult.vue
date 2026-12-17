<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import type { AdminErrorInfo } from '../../api/errors.ts'
import type { InstrumentAssetRegisterResponse, InstrumentRiskSection, InstrumentWriteResponse } from '../../api/generated/adminApi.ts'
import { Banner } from '../../shared/ui/index.ts'
import RiskParamsView from './RiskParamsView.vue'
import { adoptionFacts, GATE_REFUSALS, hashPrefix, KNOWN_REFUSALS } from './catalogModel.ts'

// 上币／下币结果的具名呈现：not_supported 的 200（非错误）；成功＝「已发布」与「采用事实」分开说（逐个子系统列出，不下「已生效」结论）；
// 目录的具名拒绝（reason 原样）。9001 catalog_unknown（结果未知）由对话框通用错误条给出（adminErrors.catalog_unknown）。
// updated：本次是修改参数：成功后另说「待采用」，各端点采用情况看本页推送状态卡；revision_conflict／instrument_not_halted 的拒绝另带下一步提示。
// listed：本次是上币：成功后提示「上币不等于开放交易」与接下来的两步（设标记价、恢复交易）；risk：本次提交的风险参数（取自发出的请求体），原样列出。
// registered：本次是登记（不是上币／下币）：登记不触发采用，不列采用事实，改提示「已登记（未上币）」。
const props = defineProps<{ response?: InstrumentWriteResponse | null; assetRegistration?: InstrumentAssetRegisterResponse | null; assetRegistrationAction?: boolean; info?: AdminErrorInfo | null; registered?: boolean; updated?: boolean; listed?: boolean; risk?: InstrumentRiskSection; riskScale?: number | null; riskAsset?: string | null }>()
const { t, te } = useI18n()

const applied = computed(() => (props.response && props.response.result === 'applied' ? props.response : null))
const facts = computed(() => (applied.value && !props.registered ? adoptionFacts(applied.value.adopted_by, applied.value.release_id) : null))
const notAdopted = computed(() => (facts.value ?? []).filter((f) => !f.adopted).length)
const reason = computed(() => props.info?.closeData?.['reason'] ?? 'unknown')
const refusedText = computed(() => {
  const data = props.info?.closeData
  const field = data?.['asset_field']
  const code = data?.['asset_code']
  if (reason.value === 'unknown_asset' && code && (field === 'base_asset' || field === 'quote_asset' || field === 'settle_asset')) {
    return t('instruments.assets.unknownField', { field: t(`instruments.catalog.fields.${field}`), code })
  }
  const key = `instruments.catalog.refusedReason.${reason.value}`
  const known = ([...KNOWN_REFUSALS, ...GATE_REFUSALS] as readonly string[]).includes(reason.value)
  return known && te(key) ? t(key) : t('instruments.catalog.refusedReason.other', { reason: reason.value })
})
const HINTED = ['revision_conflict', 'instrument_not_halted']
const refusalHint = computed(() => (HINTED.includes(reason.value) ? t(`instruments.catalog.update.result.hint.${reason.value}`) : ''))
</script>

<template>
  <template v-if="assetRegistration">
    <Banner
      v-if="assetRegistration.result === 'not_supported'"
      variant="info"
      data-testid="asset-not-supported-result"
    >
      {{ t('instruments.assets.status.not_supported') }}
    </Banner>
    <Banner
      v-else-if="assetRegistration.asset"
      variant="info"
      data-testid="asset-registered"
    >
      {{ t('instruments.assets.registered', { code: assetRegistration.asset.code, id: assetRegistration.asset.id }) }}
    </Banner>
  </template>
  <template v-else-if="response">
    <Banner
      v-if="response.result === 'not_supported'"
      variant="info"
      data-testid="catalog-not-supported-result"
    >
      {{ t('instruments.catalog.result.notSupported') }}
    </Banner>
    <template v-else-if="applied">
      <Banner
        v-if="registered"
        variant="info"
        data-testid="catalog-registered"
      >
        {{ t('instruments.catalog.result.registered') }}
      </Banner>
      <Banner
        variant="info"
        data-testid="catalog-published"
      >
        {{ t('instruments.catalog.result.published', { release: applied.release_id ?? '?', hash: hashPrefix(applied.content_hash ?? '?') }) }}
        <dl class="ids">
          <dt>{{ t('instruments.catalog.releaseId') }}</dt>
          <dd
            class="mono"
            data-testid="catalog-result-release"
          >
            {{ applied.release_id }}
          </dd>
          <dt>{{ t('instruments.catalog.contentHash') }}</dt>
          <dd
            class="mono"
            data-testid="catalog-result-hash"
          >
            {{ applied.content_hash }}
          </dd>
        </dl>
      </Banner>
      <Banner
        v-if="applied.finalization"
        :variant="applied.finalization === 'pending' ? 'warn' : 'info'"
        data-testid="catalog-finalization"
      >
        {{ t(`instruments.catalog.finalization.${applied.finalization}`) }}
      </Banner>
      <Banner
        v-if="listed"
        variant="warn"
        data-testid="catalog-listed-next"
      >
        {{ t('instruments.catalog.result.listedNext') }}
      </Banner>
      <RiskParamsView
        v-if="listed && risk"
        :risk="risk"
        :scale="riskScale ?? null"
        :asset="riskAsset ?? null"
        :title="t('instruments.catalog.risk.view.submitted')"
        testid="catalog-listed-risk"
      />
      <Banner
        v-if="updated"
        variant="warn"
        data-testid="catalog-update-pending"
      >
        {{ t('instruments.catalog.update.result.pending') }}
      </Banner>
      <template v-if="facts">
        <Banner
          v-if="facts.length === 0"
          variant="warn"
          data-testid="catalog-adoption-pending"
        >
          {{ t('instruments.catalog.result.noReports') }}
        </Banner>
        <Banner
          v-else
          :variant="notAdopted === 0 ? 'info' : 'warn'"
          :data-testid="notAdopted === 0 ? 'catalog-adoption-all' : 'catalog-adoption-pending'"
        >
          <span data-testid="catalog-adoption-summary">{{ notAdopted === 0 ? t('instruments.catalog.result.allListed', { n: facts.length }) : t('instruments.catalog.result.someMissing', { m: notAdopted }) }}</span>
          <ul
            class="facts"
            data-testid="catalog-adoption-facts"
          >
            <li
              v-for="f in facts"
              :key="f.subsystem"
              :data-testid="`catalog-adoption-${f.subsystem}`"
            >
              {{ f.adopted ? t('instruments.catalog.result.factAdopted', { subsystem: f.subsystem, release: f.release }) : t('instruments.catalog.result.factNot', { subsystem: f.subsystem }) }}
            </li>
          </ul>
        </Banner>
      </template>
    </template>
  </template>
  <Banner
    v-else-if="info && info.kind === 'catalog_refused'"
    variant="error"
    :data-testid="`catalog-refused-${reason}`"
  >
    {{ t(assetRegistrationAction ? 'instruments.assets.refused' : 'instruments.catalog.result.refused', { text: refusedText }) }}
    <p
      v-if="refusalHint"
      class="hint"
      :data-testid="`catalog-refused-hint-${reason}`"
    >
      {{ refusalHint }}
    </p>
  </Banner>
</template>

<style scoped>
.ids {
  display: grid;
  grid-template-columns: max-content 1fr;
  gap: 2px var(--sp-3);
  margin: var(--sp-2) 0 0;
}
.ids dt {
  color: var(--text-2);
}
.ids dd {
  margin: 0;
  overflow-wrap: anywhere;
}
.facts {
  margin: var(--sp-2) 0 0;
  padding-left: var(--sp-4);
}
.hint {
  margin: var(--sp-2) 0 0;
}
.mono {
  font-family: var(--font-mono);
}
</style>
