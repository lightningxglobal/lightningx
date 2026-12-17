<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import type { InstrumentAssetsResponse } from '../../api/generated/adminApi.ts'
import { Banner, Button, Card } from '../../shared/ui/index.ts'
import type { useCatalog } from './useCatalog.ts'

const props = defineProps<{ assets: ReturnType<typeof useCatalog<InstrumentAssetsResponse>>; canWrite: boolean }>()
const emit = defineEmits<{ register: [] }>()
const { t } = useI18n()
const data = computed(() => props.assets.data.value)
</script>

<template>
  <Card
    pad="lg"
    data-testid="asset-catalog-card"
  >
    <template #header>
      <div class="heading">
        <h2>{{ t('instruments.assets.title') }}</h2>
        <Button
          v-if="canWrite && !assets.failed.value && data?.status === 'ok'"
          :disabled="assets.loading.value"
          variant="danger"
          data-testid="open-registerInstrumentAsset"
          @click="emit('register')"
        >
          {{ t('danger.actions.registerInstrumentAsset.entry') }}
        </Button>
      </div>
    </template>
    <Banner
      v-if="assets.failed.value || data?.status === 'unavailable'"
      variant="warn"
      data-testid="assets-unavailable"
    >
      {{ t('instruments.assets.status.unavailable') }}
      <Button
        :disabled="assets.loading.value"
        data-testid="asset-retry"
        @click="assets.load()"
      >
        {{ t('instruments.catalog.retry') }}
      </Button>
    </Banner>
    <p v-else-if="!data">
      {{ t('app.loading') }}
    </p>
    <Banner
      v-else-if="data.status !== 'ok'"
      variant="info"
      :data-testid="`assets-${data.status}`"
    >
      {{ t(`instruments.assets.status.${data.status}`) }}
    </Banner>
    <template v-else>
      <p v-if="!data.items?.length">
        {{ t('instruments.assets.empty') }}
      </p>
      <table
        v-else
        class="assets"
        :aria-label="t('instruments.assets.title')"
      >
        <thead>
          <tr>
            <th
              v-for="column in ['id', 'code', 'amountScale']"
              :key="column"
              scope="col"
            >
              {{ t(`instruments.assets.columns.${column}`) }}
            </th>
          </tr>
        </thead>
        <tbody>
          <tr
            v-for="asset in data.items"
            :key="asset.id"
            :data-testid="`asset-row-${asset.code}`"
          >
            <td>{{ asset.id }}</td>
            <td>{{ asset.code }}</td>
            <td>{{ asset.amount_scale }}</td>
          </tr>
        </tbody>
      </table>
    </template>
  </Card>
</template>

<style scoped>
.heading {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: var(--sp-2);
}
h2 {
  margin: 0;
  font-size: 16px;
}
.assets {
  width: 100%;
  border-collapse: collapse;
}
.assets th,
.assets td {
  border-bottom: 1px solid var(--hairline);
  padding: var(--sp-2);
  text-align: start;
}
.assets th {
  color: var(--text-2);
}
.assets td {
  font-variant-numeric: tabular-nums;
}
</style>
