<script setup lang="ts">
import { useI18n } from 'vue-i18n'

const { t } = useI18n()
</script>

<template>
  <div
    data-testid="app-root"
    :aria-label="t('app.title')"
  >
    <RouterView />
  </div>
</template>
