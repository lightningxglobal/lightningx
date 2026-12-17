<script setup lang="ts">
import { ref } from 'vue'
import { useI18n } from 'vue-i18n'
import type { IamWriteResponse } from '../../api/iam.ts'
import { Banner, Button } from '../../shared/ui/index.ts'

// 一次性令牌：只在创建管理员的成功回执里。令牌只活在 props 里（来自对话框的结果），不写任何存储、不进日志、不进 URL；
// 点「我已保存」或关闭对话框，上层就把它从内存里抹掉（useDangerousAction.scrubSecrets），此后 DOM 里不再有。
const props = defineProps<{ iam: IamWriteResponse | undefined }>()
const emit = defineEmits<{ saved: [] }>()
const { t } = useI18n()
const copied = ref<'idle' | 'ok' | 'failed'>('idle')

async function copy(): Promise<void> {
  const tok = props.iam?.password
  if (!tok) return
  try {
    await navigator.clipboard.writeText(tok)
    copied.value = 'ok'
  } catch {
    copied.value = 'failed'
  }
}
</script>

<template>
  <div
    v-if="iam?.password !== undefined"
    class="tp"
    data-testid="iam-token-panel"
  >
    <Banner variant="warn">
      <strong>{{ t('iam.password.title') }}</strong>
      {{ t('iam.password.warn') }}
    </Banner>
    <code
      class="tok"
      data-testid="iam-token"
    >{{ iam.password }}</code>
    <div class="row">
      <Button
        data-testid="iam-token-copy"
        @click="copy"
      >
        {{ t('iam.password.copy') }}
      </Button>
      <span
        class="msg"
        role="status"
        data-testid="iam-token-copy-status"
      >{{ copied === 'ok' ? t('iam.password.copied') : copied === 'failed' ? t('iam.password.copyFailed') : '' }}</span>
      <Button
        variant="primary"
        data-testid="iam-token-saved"
        @click="emit('saved')"
      >
        {{ t('iam.password.saved') }}
      </Button>
    </div>
  </div>
  <Banner
    v-else-if="iam?.password_issued || iam?.password_shown_before"
    variant="info"
    data-testid="iam-token-gone"
  >
    {{ iam.password_shown_before ? t('iam.password.replayed') : t('iam.password.gone') }}
  </Banner>
</template>

<style scoped>
.tp {
  display: grid;
  gap: var(--sp-3);
}
.tok {
  display: block;
  padding: var(--sp-3);
  border: 1px solid var(--border-strong);
  border-radius: 8px;
  background: var(--surface-2);
  font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
  word-break: break-all;
  user-select: all;
}
.row {
  display: flex;
  align-items: center;
  gap: var(--sp-3);
  flex-wrap: wrap;
}
.msg {
  color: var(--text-2);
  font-size: 13px;
}
</style>
