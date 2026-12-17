<script setup lang="ts">
import { watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useApi } from '../../api/index.ts'
import { cellText, scaledText } from '../../shared/reads/cell.ts'
import ReadStatus from '../../shared/reads/ReadStatus.vue'
import { useReadList } from '../../shared/reads/useReadList.ts'
import { Button, Card } from '../../shared/ui/index.ts'

const props = defineProps<{ group: string }>()
const { t } = useI18n()
const columns = ['sequence', 'account', 'bucket', 'asset', 'amount', 'kind', 'operation', 'event_time'] as const
const list = useReadList({ perm: 'risk.read', fetch: (page, signal) => useApi().riskInsuranceLedger(props.group, page, signal) })
watch(() => props.group, () => void list.load(), { immediate: true })
defineExpose({ reload: list.load })
</script>

<template>
  <Card pad="lg" data-testid="insurance-ledger">
    <h3>{{ t('riskFund.read.insurance.title') }}</h3>
    <ReadStatus :list="list" who="account" testid="insurance" />
    <p v-if="list.status.value === 'ok' && list.rows.value.length === 0">
      {{ t('riskFund.read.insurance.empty') }}
    </p>
    <div v-else-if="list.status.value === 'ok'" class="ledger-table">
      <table>
        <thead>
          <tr>
            <th v-for="column in columns" :key="column" scope="col">
              {{ t(`riskFund.read.insurance.columns.${column}`) }}
            </th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="row in list.rows.value" :key="`${row['incarnation']}/${row['sequence']}/${row['index']}`">
            <td v-for="column in columns" :key="column">
              <template v-if="column === 'sequence'">{{ row['incarnation'] }}/{{ row['sequence'] }}/{{ row['index'] }}</template>
              <template v-else-if="column === 'amount'">{{ scaledText(row['amount'], row['scale']) }}</template>
              <template v-else-if="column === 'event_time' && !row[column]">{{ t('riskFund.read.insurance.unknownTime') }}</template>
              <template v-else>{{ cellText(row[column]) }}</template>
            </td>
          </tr>
        </tbody>
      </table>
      <Button v-if="list.nextCursor.value" :disabled="list.moreBusy.value" @click="list.more()">
        {{ t('riskFund.read.more') }}
      </Button>
    </div>
  </Card>
</template>

<style scoped>
.ledger-table { overflow-x: auto; }
table { width: 100%; border-collapse: collapse; }
th, td { padding: 0.5rem; text-align: start; white-space: nowrap; }
</style>
