<script setup lang="ts">
import { onMounted, ref } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { useI18n } from 'vue-i18n'
import { Banner, Button, Input } from '../../shared/ui/index.ts'
import { useSessionStore } from '../../stores/session.ts'
import { useApi } from '../../api/index.ts'
import { sanitizeNext } from '../../app/safeNext.ts'

const { t } = useI18n()
const session = useSessionStore()
const router = useRouter()
const route = useRoute()
const name = ref('')
const password = ref('')
const code = ref('')
const totp = ref(false)
const bootstrap = ref<boolean | null>(null)
const statusFailed = ref(false)
const invalid = ref(false)
const reveal = ref(false)
async function loadStatus() {
  statusFailed.value = false
  try {
    const status = await useApi().sessionStatus()
    bootstrap.value = status.bootstrap_required
    totp.value = status.totp_required === true
  } catch {
    bootstrap.value = null
    statusFailed.value = true
  }
}
onMounted(loadStatus)
async function submit() {
  invalid.value = !name.value.trim() || !password.value || (totp.value && !/^\d{6}$/.test(code.value))
  session.error = null
  if (invalid.value || bootstrap.value === null || session.loggingIn) return
  const result = session.login(name.value.trim(), password.value, bootstrap.value, totp.value ? code.value : undefined)
  code.value = ''
  password.value = ''
  if (await result) await router.replace(sanitizeNext(route.query['next'], router) ?? '/')
  else if (bootstrap.value) await loadStatus()
}
</script>

<template>
  <main class="login" data-testid="login-page">
    <aside class="identity">
      <div class="wordmark"><span class="brand-symbol" aria-hidden="true">M</span> Matching</div>
      <div class="identity-title">{{ t('login.brand') }}</div>
      <div class="identity-foot">Matching Platform · Admin Console</div>
    </aside>
    <section class="entry">
      <form class="form" @submit.prevent="submit">
        <h1>{{ t(bootstrap ? 'login.firstTitle' : 'login.title') }}</h1>
        <p v-if="bootstrap" class="note">{{ t('login.firstHint') }}</p>
        <Banner v-if="session.logoutPending" variant="warn">
          {{ t('login.pendingLogout') }}
          <Button @click="session.logout()">{{ t('overview.retry') }}</Button>
        </Banner>
        <Banner v-if="statusFailed" variant="error">
          {{ t('login.errors.unreachableTitle') }}
          <Button @click="loadStatus">{{ t('overview.retry') }}</Button>
        </Banner>
        <Banner v-else-if="session.endedReason === 'idle'" variant="info" data-testid="idle-ended">
          {{ t('login.idleEnded', { minutes: Math.round(session.idleMs / 60000) }) }}
        </Banner>
        <Banner v-else-if="session.endedReason === 'auth'" variant="info" data-testid="auth-ended">
          {{ t('login.authExpired') }}
        </Banner>
        <Input v-model="name" :label="t('login.name')" autocomplete="username" data-testid="name-input" />
        <Input
          v-model="password"
          :label="t('login.password')"
          :type="reveal ? 'text' : 'password'"
          :autocomplete="bootstrap ? 'new-password' : 'current-password'"
          :hint="bootstrap ? t('login.passwordHint') : undefined"
          data-testid="password-input"
        />
        <label class="show"><input v-model="reveal" type="checkbox">{{ t('login.show') }}</label>
        <Input v-if="totp" v-model="code" :label="t('login.totp')" autocomplete="one-time-code" data-testid="totp-input" />
        <p v-if="invalid" role="alert">{{ t('login.required') }}</p>
        <Banner v-if="session.error" variant="error" :data-testid="'error-' + session.error.kind.replaceAll('_', '-')">
          {{ t(session.error.kind === 'auth_failed' ? 'login.errors.authFailedTitle' : session.error.kind === 'unreachable' ? 'login.errors.unreachableTitle' : 'login.errors.unexpectedBody', { code: session.error.code, requestId: session.error.requestId }) }}
        </Banner>
        <Button
          type="submit"
          variant="primary"
          :disabled="bootstrap === null || session.logoutPending"
          :loading="session.loggingIn"
          data-testid="submit"
        >
          {{ t(session.loggingIn ? 'login.submitting' : bootstrap ? 'login.create' : 'login.submit') }}
        </Button>
      </form>
    </section>
  </main>
</template>

<style scoped>
.login {
  display: grid;
  grid-template-columns: 1.05fr 1fr;
  min-height: 100dvh;
  background: var(--bg);
  color: var(--text);
}
.identity {
  display: flex;
  flex-direction: column;
  justify-content: space-between;
  position: relative;
  overflow: hidden;
  padding: clamp(28px, 5vw, 88px);
  color: #effaf9;
  background: radial-gradient(ellipse at 95% 70%, #195e66, transparent 57%), linear-gradient(145deg, #0d1b35, #112b3d 55%, #0b4043);
  isolation: isolate;
}
.identity::after {
  position: absolute;
  z-index: -1;
  inset: 16% -48% -38% 14%;
  content: '';
  transform: rotate(-24deg);
  border-radius: 40%;
  background: repeating-radial-gradient(ellipse at center, transparent 0 20px, #6be4cf33 21px, transparent 22px 36px);
}
.wordmark { display: flex; align-items: center; gap: 12px; font-weight: 650; font-size: 22px; }
.brand-symbol { border: 1px solid #81c9c0; border-radius: 9px; padding: 2px 9px; }
.identity-title { font-size: clamp(40px, 5vw, 84px); font-weight: 650; line-height: 1.12; max-width: 8em; }
.identity-foot { font-size: 13px; color: #c0d8df; }
.entry { display: grid; align-items: center; justify-items: center; padding: 40px 24px; }
.form { width: min(100%, 390px); display: grid; gap: 18px; }
.form h1 { margin: 0 0 8px; font-size: clamp(26px, 3.2vw, 42px); letter-spacing: -0.035em; }
.note, .show { color: var(--text-2); }
.note { margin: 0; }
.show { display: flex; align-items: center; gap: 8px; }
@media (max-width: 760px) {
  .login { grid-template-columns: 1fr; grid-template-rows: auto 1fr; }
  .identity { gap: 26px; }
  .identity-title { font-size: 32px; }
  .identity-foot { display: none; }
  .entry { align-items: start; }
}
</style>
