<script setup lang="ts">
import { useRoute, useRouter } from 'vue-router'
import { useI18n } from 'vue-i18n'
import { Button, Card, EmptyState } from '../../shared/ui/index.ts'

const { t } = useI18n()
const route = useRoute()
const router = useRouter()
</script>

<template>
  <div data-testid="not-found-page">
    <Card>
      <EmptyState
        :title="t('pages.notFound')"
        :description="t('notFound.body', { path: route.path })"
      >
        <template #actions>
          <Button @click="router.push('/')">
            {{ t('notFound.back') }}
          </Button>
        </template>
      </EmptyState>
    </Card>
  </div>
</template>
