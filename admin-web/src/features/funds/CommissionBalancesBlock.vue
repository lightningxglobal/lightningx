<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useApi } from '../../api/index.ts'
import { cellText, scaledText } from '../../shared/reads/cell.ts'
import ReadStatus from '../../shared/reads/ReadStatus.vue'
import { useReadList } from '../../shared/reads/useReadList.ts'
import { Button, Card, Select } from '../../shared/ui/index.ts'
import { useSessionStore } from '../../stores/session.ts'

const props = defineProps<{ groups: string[] }>()
const { t } = useI18n()
const api = useApi()
const session = useSessionStore()
const group = ref('')
const options = computed(() => props.groups.map((id) => ({ value: id, label: t('riskFund.groupTitle', { group: id }) })))
watch(() => props.groups, (ids) => {
  if (!ids.includes(group.value)) group.value = ids[0] ?? ''
}, { immediate: true })
const list = useReadList({ perm: 'risk.read', fetch: (_page, signal) => api.getCommissionBalances(group.value, signal) })
watch(group, (id) => {
  if (id !== '') void list.load()
}, { immediate: true })
</script>

<template>
  <Card
    pad="lg"
    data-testid="commission-balances"
  >
    <h2>{{ t('funds.commission.title') }}</h2>
    <p>{{ t('funds.commission.description') }}</p>
    <p
      v-if="!session.has('risk.read')"
      data-testid="commission-balances-noperm"
    >
      {{ t('funds.commission.noPerm') }}
    </p>
    <p v-else-if="group === ''">
      {{ t('funds.commission.noGroup') }}
    </p>
    <template v-else>
      <div class="controls">
        <Select
          v-model="group"
          :label="t('riskFund.read.group')"
          :options="options"
          data-testid="commission-balances-group"
        />
        <Button
          data-testid="commission-balances-reload"
          :disabled="list.status.value === 'loading'"
          @click="list.load()"
        >
          {{ t('riskFund.read.reload') }}
        </Button>
      </div>
      <ReadStatus
        :list="list"
        who="account"
        testid="commission-balances"
      />
      <p
        v-if="list.status.value === 'ok' && list.rows.value.length === 0"
        data-testid="commission-balances-empty"
      >
        {{ t('funds.commission.empty') }}
      </p>
      <div
        v-else-if="list.status.value === 'ok'"
        class="table-wrap"
      >
        <table
          data-testid="commission-balances-table"
          :aria-label="t('funds.commission.title')"
        >
          <thead>
            <tr>
              <th scope="col">
                {{ t('funds.commission.asset') }}
              </th>
              <th
                scope="col"
                class="balance"
              >
                {{ t('funds.commission.balance') }}
              </th>
            </tr>
          </thead>
          <tbody>
            <tr
              v-for="row in list.rows.value"
              :key="cellText(row['asset'])"
            >
              <th scope="row">
                {{ cellText(row['asset']) }}
              </th>
              <td class="balance">
                {{ scaledText(row['amount'], row['scale']) }}
              </td>
            </tr>
          </tbody>
        </table>
      </div>
    </template>
  </Card>
</template>

<style scoped>
.controls {
  display: flex;
  flex-wrap: wrap;
  align-items: flex-end;
  gap: var(--sp-3);
  margin-bottom: var(--sp-3);
}
.table-wrap { overflow-x: auto; }
table { width: 100%; border-collapse: collapse; }
th, td { padding: var(--sp-2); text-align: start; }
.balance { text-align: end; font-variant-numeric: tabular-nums; white-space: nowrap; }
</style>
