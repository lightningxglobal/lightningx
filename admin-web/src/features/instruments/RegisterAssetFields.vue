<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { Input } from '../../shared/ui/index.ts'
import type { DangerousAction } from '../danger/useDangerousAction.ts'

const props = defineProps<{ action: DangerousAction; disabled: boolean }>()
const { t } = useI18n()
const payload = props.action.form.payload
const invalidCode = computed(() => props.action.extra.value.includes('asset_code_invalid'))
const invalidScale = computed(() => props.action.extra.value.includes('asset_scale_invalid'))
</script>

<template>
  <Input
    :model-value="String(payload.code ?? '')"
    :label="t('instruments.assets.columns.code')"
    :hint="invalidCode ? undefined : t('instruments.assets.codeHint')"
    :error="invalidCode ? t('instruments.assets.codeHint') : undefined"
    :disabled="disabled"
    autocomplete="off"
    data-testid="field-asset-code"
    @update:model-value="payload.code = $event"
  />
  <Input
    :model-value="String(payload.amount_scale ?? '')"
    :label="t('instruments.assets.columns.amountScale')"
    :hint="invalidScale ? undefined : t('instruments.assets.scaleHint')"
    :error="invalidScale ? t('instruments.assets.scaleHint') : undefined"
    :disabled="disabled"
    autocomplete="off"
    data-testid="field-asset-amount-scale"
    @update:model-value="payload.amount_scale = $event"
  />
</template>
