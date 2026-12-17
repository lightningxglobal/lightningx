<script setup lang="ts">
import { useI18n } from 'vue-i18n'
import type { InstrumentRiskSection } from '../../api/generated/adminApi.ts'
import { FUNDING_FIELDS, minorToDecimal, RISK_INT_FIELDS, type RiskIntField } from './riskForm.ts'

// 一个合约的风险参数（只读）：合约目录的行详情（当前值）与上币成功的回执（本次提交的值）共用。
// 金额按结算资产精度显示为十进制金额；读不到精度（scale 为 null）时显示最小单位的整数并写明。值为 0 的项写出 0 的含义。
const props = defineProps<{ risk: InstrumentRiskSection; scale: number | null; asset: string | null; title: string; testid: string }>()
const { t } = useI18n()
const amount = (minor: string): string => minorToDecimal(minor, props.scale)
const ZERO_NOTED: readonly RiskIntField[] = ['maker_fee_bps', 'taker_fee_bps', 'liquidation_fee_bps', 'limit_band_bps', 'max_open_orders']
const zeroNote = (k: RiskIntField): string => (props.risk[k] === 0 && ZERO_NOTED.includes(k) ? t(`instruments.catalog.risk.zero.${k}`) : '')
</script>

<template>
  <div
    class="risk"
    :data-testid="testid"
  >
    <strong>{{ title }}</strong>
    <p
      class="unit"
      :data-testid="`${testid}-unit`"
    >
      {{ scale === null ? t('instruments.catalog.risk.view.unitMinor') : t('instruments.catalog.risk.view.unitDecimal', { asset: asset ?? '' }) }}
    </p>
    <table class="rt">
      <thead>
        <tr>
          <th scope="col">
            {{ t('instruments.catalog.risk.view.bracket') }}
          </th>
          <th
            v-for="k in ['max_notional', 'im_bps', 'mm_bps']"
            :key="k"
            scope="col"
          >
            {{ t(`instruments.catalog.risk.fields.${k}`) }}
          </th>
        </tr>
      </thead>
      <tbody>
        <tr
          v-for="(b, n) in risk.brackets"
          :key="n"
          :data-testid="`${testid}-bracket-${n}`"
        >
          <td>{{ n + 1 }}</td>
          <td>{{ amount(b.max_notional) }}</td>
          <td>{{ b.im_bps }}</td>
          <td>{{ b.mm_bps }}</td>
        </tr>
      </tbody>
    </table>
    <dl class="dl">
      <template
        v-for="k in RISK_INT_FIELDS"
        :key="k"
      >
        <dt>{{ t(`instruments.catalog.risk.fields.${k}`) }}</dt>
        <dd :data-testid="`${testid}-${k}`">
          {{ risk[k] }}<span
            v-if="zeroNote(k)"
            class="note"
          >（{{ zeroNote(k) }}）</span>
        </dd>
      </template>
      <dt>{{ t('instruments.catalog.risk.fields.max_order_notional') }}</dt>
      <dd :data-testid="`${testid}-max_order_notional`">
        {{ risk.max_order_notional === undefined ? t('instruments.catalog.risk.view.noCap') : amount(risk.max_order_notional) }}
      </dd>
    </dl>
    <template v-if="risk.funding">
      <strong>{{ t('instruments.catalog.risk.funding.title') }}</strong>
      <dl
        class="dl"
        :data-testid="`${testid}-funding`"
      >
        <template
          v-for="k in FUNDING_FIELDS"
          :key="k"
        >
          <dt>{{ t(`instruments.catalog.risk.funding.fields.${k}`) }}</dt>
          <dd :data-testid="`${testid}-funding-${k}`">
            {{ k === 'impact_margin_notional' ? amount(risk.funding[k]) : risk.funding[k] }}
          </dd>
        </template>
      </dl>
    </template>
  </div>
</template>

<style scoped>
.risk {
  display: flex;
  flex-direction: column;
  gap: var(--sp-2);
}
.unit {
  margin: 0;
  color: var(--text-2);
  font-size: var(--fs-caption);
}
.rt {
  width: max-content;
  max-width: 100%;
  border-collapse: collapse;
  font-size: 13px;
}
.rt th,
.rt td {
  padding: 2px 12px 2px 0;
  text-align: left;
  font-variant-numeric: tabular-nums;
}
.rt th {
  color: var(--text-2);
  font-weight: var(--fw-semibold);
}
.rt td,
.dl dd {
  font-family: var(--font-mono);
}
.dl {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(220px, 1fr));
  gap: var(--sp-2) var(--sp-6);
  margin: 0;
}
.dl dt {
  color: var(--text-2);
  font-size: var(--fs-caption);
}
.dl dd {
  margin: 0;
}
.note {
  font-family: inherit;
  color: var(--text-2);
}
</style>
