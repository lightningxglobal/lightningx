<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import type { AccountPositionRow } from '../../api/generated/adminApi.ts'
import { Banner, Button, Input } from '../../shared/ui/index.ts'
import { compareDecimal } from '../overview/decimal.ts'
import type { PositionsSource } from './usePositions.ts'

// 持仓与手工平仓面板：读持仓表；有写档时行内「手工平仓」。读口各种具名状态下表单仍可手工填合约与数量。
const props = defineProps<{ positions: PositionsSource; canWrite: boolean }>()
const emit = defineEmits<{ close: [row: AccountPositionRow | null] }>()
const { t } = useI18n()

// 标记价年龄超过这个值（毫秒）就警示；与风控自己的新鲜度判断无关，只是提醒操作员。
const STALE_MS = '60000'

const p = props.positions
const status = computed(() => p.status.value)
const reason = computed(() => p.data.value?.unavailable ?? '')
const mode = (r: AccountPositionRow) => 'margin_mode' in r && typeof r.margin_mode === 'string' ? r.margin_mode : ''
const stale = (r: AccountPositionRow): boolean => !!r.mark_age_ms && compareDecimal(r.mark_age_ms, STALE_MS) === 1
const noMark = (r: AccountPositionRow): boolean => r.mark_price === '' || compareDecimal(r.mark_price, '0') === 0
const cols = ['instrument', 'qty', 'cost', 'mark', 'age', 'upl', 'mm', 'liq'] as const
</script>

<template>
  <div data-testid="positions-panel">
    <div class="lookup">
      <Input
        v-model="p.account.value"
        :label="t('accounts.positions.account')"
        :hint="t('accounts.fields.userHint')"
        autocomplete="off"
        data-testid="pos-account"
      />
      <Input
        v-model="p.group.value"
        :label="t('accounts.positions.group')"
        :hint="t('accounts.positions.groupHint')"
        autocomplete="off"
        data-testid="pos-group"
      />
      <Button
        :disabled="!p.inputOk.value || status === 'loading'"
        data-testid="pos-load"
        @click="p.load()"
      >
        {{ status === 'idle' ? t('accounts.positions.load') : t('accounts.positions.reload') }}
      </Button>
      <Button
        v-if="canWrite"
        variant="danger"
        :disabled="!p.inputOk.value"
        data-testid="pos-manual"
        @click="emit('close', null)"
      >
        {{ t('accounts.positions.manual') }}
      </Button>
    </div>

    <p
      v-if="status === 'idle'"
      class="note"
      data-testid="pos-idle"
    >
      {{ t('accounts.positions.needInput') }}
    </p>
    <p
      v-else-if="status === 'loading'"
      class="note"
    >
      {{ t('accounts.positions.loading') }}
    </p>
    <Banner
      v-else-if="status !== 'ok'"
      variant="warn"
      :data-testid="`pos-status-${status}`"
    >
      {{ t(`accounts.positions.status.${status}`, { reason }) }}
    </Banner>
    <template v-else>
      <p
        class="note"
        data-testid="pos-asof"
      >
        {{ t('accounts.positions.asOf', { asOf: p.data.value?.as_of ?? '—', source: p.data.value?.source ?? '—' }) }}
        <span v-if="p.data.value?.follower">▲ {{ t('accounts.positions.follower') }}</span>
      </p>
      <p
        v-if="p.rows.value.length === 0"
        class="note"
        data-testid="pos-empty"
      >
        {{ t('accounts.positions.empty') }}
      </p>
      <div
        v-else
        class="wrap"
      >
        <table
          class="tbl"
          data-testid="pos-table"
        >
          <thead>
            <tr>
              <th
                v-for="c in cols"
                :key="c"
                scope="col"
              >
                {{ t(`accounts.positions.columns.${c}`) }}
              </th>
              <th
                v-if="canWrite"
                scope="col"
              >
                {{ t('accounts.positions.columns.action') }}
              </th>
            </tr>
          </thead>
          <tbody>
            <tr
              v-for="r in p.rows.value"
              :key="r.instrument + mode(r)"
              :data-testid="`pos-row-${r.instrument}`"
            >
              <td>{{ r.instrument }} {{ mode(r) }}</td>
              <td class="num">
                {{ r.qty }}
              </td>
              <td class="num">
                {{ r.cost_basis }}
              </td>
              <td class="num">
                {{ noMark(r) ? '—' : r.mark_price }}
                <span
                  v-if="noMark(r)"
                  class="warn"
                  data-testid="pos-nomark"
                >▲ {{ t('accounts.positions.noMark') }}</span>
              </td>
              <td class="num">
                {{ r.mark_age_ms || '—' }}
                <span
                  v-if="stale(r)"
                  class="warn"
                  data-testid="pos-stale"
                >▲ {{ t('accounts.positions.stale') }}</span>
              </td>
              <td class="num">
                {{ r.unrealized_pnl || '—' }}
              </td>
              <td class="num">
                {{ r.maintenance_margin || '—' }}
              </td>
              <td>
                <span
                  v-if="r.liquidating"
                  class="warn"
                  data-testid="pos-liq"
                >▲ {{ t('accounts.positions.liquidating') }}</span>
                <span v-else-if="r.liquidating == null">—</span>
              </td>
              <td v-if="canWrite">
                <Button
                  variant="danger"
                  :data-testid="`pos-close-${r.instrument}`"
                  @click="emit('close', r)"
                >
                  {{ t('accounts.positions.close') }}
                </Button>
              </td>
            </tr>
          </tbody>
        </table>
      </div>
      <p class="note">
        {{ t('accounts.positions.costNote') }}
      </p>
    </template>
  </div>
</template>

<style scoped>
.lookup {
  display: flex;
  align-items: flex-end;
  gap: var(--sp-3);
  flex-wrap: wrap;
  margin-bottom: var(--sp-3);
}
.note {
  margin: 0 0 var(--sp-2);
  color: var(--text-2);
  font-size: 13px;
}
.wrap {
  overflow-x: auto;
}
.tbl {
  border-collapse: collapse;
  width: 100%;
  font-size: 14px;
}
.tbl th,
.tbl td {
  text-align: left;
  padding: 6px 10px;
  border-bottom: 1px solid var(--border);
  white-space: nowrap;
}
.tbl .num {
  text-align: right;
  font-variant-numeric: tabular-nums;
}
.warn {
  color: var(--warn);
  font-size: 12px;
}
</style>
