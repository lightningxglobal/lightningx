<script setup lang="ts">
import { useI18n } from 'vue-i18n'
import { Banner } from '../ui/index.ts'

defineOptions({ name: 'ReadOnlyNotice' })
const { t } = useI18n()
</script>

<template>
  <Banner
    variant="info"
    data-testid="read-only-notice"
  >
    <strong>{{ t('readOnly.title') }}</strong>
    {{ t('readOnly.body') }}
  </Banner>
</template>
