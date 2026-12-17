<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import type { ReconcileAccount } from '../../api/generated/adminApi.ts'
import { formatClock } from '../../shared/format/time.ts'
import { Button, StatusPill } from '../../shared/ui/index.ts'
import type { ReconcileLookup, useReconcile } from './useReconcile.ts'

// 账户标志与用户身份状态（来自 reconcile）。没有 risk.read 的角色读不到：写明原因，不阻塞提交。
const props = defineProps<{ source: ReturnType<typeof useReconcile>; user: string; lookupKind?: ReconcileLookup; canSet?: boolean; byPage?: boolean }>()
const emit = defineEmits<{ setFlags: [account: ReconcileAccount] }>()
const { t, locale } = useI18n()

const s = computed(() => props.source)
const time = computed(() => (s.value.at.value === null ? '' : formatClock(s.value.at.value, locale.value)))
const flags = (a: ReconcileAccount) => (a.flags && a.flags.length > 0 ? a.flags.join(', ') : t('accounts.flags.none'))
const idle = computed(() => props.lookupKind === 'account'
  ? (props.user === '' ? 'needAccount' : 'badAccount')
  : (props.user === '' ? 'needUser' : 'badUser'))
const error = computed(() => props.lookupKind ? s.value.problem.value ?? 'identityReadFailed' : 'error')
</script>

<template>
  <div
    class="panel"
    data-testid="account-flags"
    :data-status="s.status.value"
  >
    <div class="lab">
      <span data-testid="flags-title">{{ byPage ? t('accounts.flags.titleByPage') : t('accounts.flags.title') }}</span>
      <span
        v-if="s.status.value === 'ok'"
        class="at"
        data-testid="flags-sampled"
      >{{ t('danger.status.sampledAt', { time }) }}</span>
    </div>
    <p
      v-if="s.status.value === 'forbidden'"
      class="muted"
      data-testid="flags-forbidden"
    >
      {{ t(s.problem.value === 'accountReadForbidden' ? 'accounts.flags.accountReadForbidden' : 'accounts.flags.forbidden') }}
    </p>
    <p
      v-else-if="s.status.value === 'idle'"
      class="muted"
      data-testid="flags-idle"
    >
      {{ t(`accounts.flags.${idle}`) }}
    </p>
    <p
      v-else-if="s.status.value === 'loading'"
      class="muted"
    >
      {{ t('accounts.flags.loading') }}
    </p>
    <p
      v-else-if="s.status.value === 'error'"
      class="muted"
      role="status"
      data-testid="flags-error"
    >
      ▲ {{ t(`accounts.flags.${error}`) }}
    </p>
    <template v-else-if="s.data.value">
      <p
        v-if="lookupKind === 'account'"
        class="muted"
        data-testid="flags-account-owner"
      >
        {{ t('accounts.flags.accountOwner', { account: user, user: s.data.value.user }) }}
      </p>
      <p
        class="meta"
        data-testid="flags-identity"
      >
        {{ t('accounts.flags.identity', { user: s.data.value.user }) }}
        <StatusPill
          :status="s.data.value.frozen ? 'unhealthy' : 'healthy'"
          :label="s.data.value.frozen ? t('accounts.flags.frozen') : t('accounts.flags.active')"
        />
        <span v-if="!s.data.value.consistent">▲ {{ t('accounts.flags.inconsistent') }}</span>
      </p>
      <p
        v-if="s.data.value.accounts.length === 0"
        class="muted"
        data-testid="flags-empty"
      >
        {{ t('accounts.flags.noAccounts') }}
      </p>
      <ul
        v-else
        class="accts"
      >
        <li
          v-for="a in s.data.value.accounts"
          :key="a.account"
          :data-testid="`flags-account-${a.account}`"
        >
          <b>{{ t('accounts.flags.account', { account: a.account }) }}</b>
          <span>{{ t('danger.status.group', { group: a.group }) }}</span>
          <span v-if="a.status === 'ok'">{{ flags(a) }}</span>
          <span v-else>▲ {{ t(`accounts.flags.status.${a.status}`) }}</span>
          <span
            v-for="d in a.differences ?? []"
            :key="d"
            class="diff"
          >▲ {{ t(`accounts.flags.diff.${d}`) }}</span>
          <Button
            v-if="canSet"
            :data-testid="`flags-set-${a.account}`"
            @click="emit('setFlags', a)"
          >
            {{ t('accounts.flags.set') }}
          </Button>
        </li>
      </ul>
    </template>
  </div>
</template>

<style scoped>
.panel {
  border-radius: 12px;
  background: var(--surface-2);
  padding: 10px 16px;
}
.lab {
  font-size: 12px;
  font-weight: 500;
  color: var(--muted);
  margin-bottom: 6px;
}
.at {
  margin-left: 8px;
  font-weight: 400;
}
.muted {
  margin: 0;
  color: var(--text-2);
  font-size: 13px;
}
.meta {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 4px 14px;
  margin: 0 0 6px;
  font-size: 14px;
}
.accts {
  display: grid;
  gap: 6px;
  margin: 0;
  padding: 0;
  list-style: none;
}
.accts li {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 4px 14px;
  font-size: 14px;
}
.diff {
  color: var(--warn);
}
</style>
