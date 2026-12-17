<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { PERMISSIONS } from '../api/generated/perms.ts'
import { LOCALES, setLocale, type LocaleCode } from '../shared/i18n/index.ts'
import AppIcon from '../shared/icons/AppIcon.vue'
import { useTheme, type ThemePreference } from '../shared/theme/theme.ts'
import { useSessionStore } from '../stores/session.ts'
import { OBSERVATORY_URL } from './env.ts'

const emit = defineEmits<{ logout: []; clearPlaces: [] }>()
const { t, n, locale } = useI18n()
const session = useSessionStore()
const { preference, setTheme } = useTheme()
const open = ref(false)
const root = ref<HTMLElement | null>(null)
const trigger = ref<HTMLButtonElement | null>(null)
const panel = ref<HTMLElement | null>(null)

// 打开时把焦点移进面板（Esc 关闭后归位到头像按钮）。
watch(open, (v) => {
  if (v) void nextTick(() => panel.value?.focus())
})

const initial = computed(() => Array.from(session.whoami?.operator ?? '?')[0]?.toUpperCase() ?? '?')

const themes: ThemePreference[] = ['system', 'light', 'dark']
const themeLabel: Record<ThemePreference, string> = {
  system: 'top.themeSystem',
  light: 'top.themeLight',
  dark: 'top.themeDark',
}
const localeName: Record<LocaleCode, string> = { 'zh-CN': '简体中文', en: 'English' }

// radiogroup 的方向键：→／↓ 下一项，←／↑ 上一项（循环），选中并把焦点跟过去（roving tabindex）。
function onRadioKey<T>(e: KeyboardEvent, list: readonly T[], current: T, pick: (v: T) => void) {
  const step = e.key === 'ArrowRight' || e.key === 'ArrowDown' ? 1 : e.key === 'ArrowLeft' || e.key === 'ArrowUp' ? -1 : 0
  if (step === 0) return
  e.preventDefault()
  const idx = list.indexOf(current)
  const next = list[(idx + step + list.length) % list.length] as T
  pick(next)
  const group = (e.currentTarget as HTMLElement).parentElement
  void nextTick(() => group?.querySelector<HTMLElement>('[aria-checked="true"]')?.focus())
}
function pickLocale(l: LocaleCode) {
  setLocale(locale, l)
}
function onDocPointer(e: Event) {
  if (open.value && root.value && !root.value.contains(e.target as Node)) open.value = false
}
function onKey(e: KeyboardEvent) {
  if (e.key === 'Escape' && open.value) {
    open.value = false
    void nextTick(() => trigger.value?.focus())
  }
}
onMounted(() => document.addEventListener('pointerdown', onDocPointer))
onBeforeUnmount(() => document.removeEventListener('pointerdown', onDocPointer))
</script>

<template>
  <div
    ref="root"
    class="op"
    @keydown="onKey"
  >
    <button
      ref="trigger"
      type="button"
      class="avatar trigger"
      aria-haspopup="dialog"
      :aria-expanded="open"
      :aria-label="`${t('top.operatorMenu')}: ${session.whoami?.operator ?? ''}`"
      data-testid="operator-menu-button"
      @click="open = !open"
    >
      {{ initial }}
    </button>
    <div
      v-if="open"
      ref="panel"
      class="panel"
      tabindex="-1"
      role="dialog"
      :aria-label="t('top.operatorMenu')"
      data-testid="operator-menu"
    >
      <div class="who">
        <span
          class="avatar"
          aria-hidden="true"
        >{{ initial }}</span>
        <div>
          <p class="name">
            {{ session.whoami?.operator }}
          </p>
          <p class="roles">
            <span class="k">{{ t('top.roles') }}</span> {{ session.whoami?.roles.join(', ') }}
          </p>
        </div>
      </div>
      <p class="row">
        <span class="k">{{ t('top.permissions') }}</span>
        {{ t('top.permissionSummary', { count: n(session.whoami?.permissions.length ?? 0), total: n(PERMISSIONS.length) }) }}
      </p>
      <p
        v-if="session.whoami?.source_restricted"
        class="row"
      >
        {{ t('top.sourceRestricted') }}
      </p>
      <p class="row">{{ t('top.savedPlacesNotice') }}</p>
      <button type="button" data-testid="clear-places" @click="emit('clearPlaces')">{{ t('top.clearPlaces') }}</button>
      <details class="permlist">
        <summary>{{ t('top.allPermissions') }}</summary>
        <ul class="perms">
          <li
            v-for="p in session.whoami?.permissions"
            :key="p"
          >
            {{ p }}
          </li>
        </ul>
      </details>
      <div class="row between">
        <span id="theme-seg-label">{{ t('top.theme') }}</span>
        <span
          class="seg"
          role="radiogroup"
          aria-labelledby="theme-seg-label"
        >
          <button
            v-for="p in themes"
            :key="p"
            type="button"
            role="radio"
            :aria-checked="preference === p"
            :tabindex="preference === p ? 0 : -1"
            :class="{ on: preference === p }"
            :data-testid="`theme-option-${p}`"
            @click="setTheme(p)"
            @keydown="onRadioKey($event, themes, p, setTheme)"
          >{{ t(themeLabel[p]) }}</button>
        </span>
      </div>
      <div class="row between">
        <span id="locale-seg-label">{{ t('top.language') }}</span>
        <span
          class="seg"
          role="radiogroup"
          aria-labelledby="locale-seg-label"
        >
          <button
            v-for="l in LOCALES"
            :key="l"
            type="button"
            role="radio"
            :aria-checked="locale === l"
            :tabindex="locale === l ? 0 : -1"
            :class="{ on: locale === l }"
            :data-testid="`locale-option-${l}`"
            @click="pickLocale(l)"
            @keydown="onRadioKey($event, LOCALES, l, pickLocale)"
          >{{ localeName[l] }}</button>
        </span>
      </div>
      <a
        class="row between link"
        :href="OBSERVATORY_URL"
        target="_blank"
        rel="noopener noreferrer"
        data-testid="observatory-link"
      >
        <span>{{ t('top.observatory') }}</span>
        <span class="mono muted">{{ OBSERVATORY_URL }}</span>
      </a>
      <p class="note">
        {{ t('top.logoutNote') }}
      </p>
      <button
        type="button"
        class="row out"
        data-testid="logout"
        @click="emit('logout')"
      >
        <AppIcon name="logout" />
        <span>{{ t('top.logout') }}</span>
      </button>
    </div>
  </div>
</template>

<style scoped>
.op {
  position: relative;
}
.avatar {
  display: grid;
  place-items: center;
  width: 36px;
  height: 36px;
  border-radius: 50%;
  background: var(--avatar-bg);
  color: var(--avatar-fg);
  font-weight: var(--fw-semibold);
}
.trigger {
  padding: 0;
  font: inherit;
  font-weight: var(--fw-semibold);
  border: 2px solid var(--surface);
  box-shadow: 0 0 0 1px var(--border-strong);
  cursor: pointer;
}
.trigger:focus-visible {
  outline: var(--focus-ring-width) solid var(--primary);
  outline-offset: var(--focus-ring-offset);
}
.panel:focus {
  outline: none;
}
.panel {
  position: absolute;
  right: 0;
  top: calc(100% + var(--sp-2));
  z-index: 60;
  width: 340px;
  max-width: calc(100vw - 2 * var(--sp-3));
  padding: var(--sp-2);
  color: var(--text);
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: var(--radius-lg);
  box-shadow: var(--shadow-pop);
}
.who {
  display: flex;
  align-items: center;
  gap: var(--sp-3);
  padding: 10px 10px var(--sp-3);
  margin-bottom: 6px;
  border-bottom: 1px solid var(--border);
}
.name {
  margin: 0;
  font-weight: var(--fw-semibold);
  line-height: 20px;
  overflow-wrap: anywhere;
}
.roles {
  margin: 0;
  font-size: var(--fs-caption);
  line-height: var(--lh-caption);
  color: var(--text-2);
}
.row {
  display: flex;
  align-items: center;
  gap: 10px;
  min-height: 40px;
  margin: 0;
  padding: var(--sp-2) 10px;
  font-size: var(--fs-table);
  line-height: var(--lh-table);
  color: var(--text-2);
}
.between {
  justify-content: space-between;
}
.k {
  color: var(--muted);
  margin-right: var(--sp-2);
}
.muted {
  color: var(--muted);
}
.link {
  text-decoration: none;
  border-radius: var(--radius-control);
}
.link:hover,
.out:hover {
  background: var(--surface-2);
}
.link:focus-visible,
.out:focus-visible,
.seg button:focus-visible,
.permlist summary:focus-visible {
  outline: var(--focus-ring-width) solid var(--primary);
  outline-offset: calc(-1 * var(--focus-ring-width));
}
.permlist {
  padding: 0 10px;
  font-size: var(--fs-caption);
}
.permlist summary {
  cursor: pointer;
  color: var(--primary);
  padding: var(--sp-1) 0;
}
.perms {
  max-height: 140px;
  overflow: auto;
  margin: var(--sp-2) 0;
  padding: var(--sp-1) var(--sp-3);
  font-family: var(--font-mono);
  line-height: var(--lh-caption);
  background: var(--surface-2);
  border-radius: var(--radius-control);
  list-style: none;
}
.seg {
  display: inline-flex;
  gap: 2px;
  padding: 2px;
  background: var(--surface-2);
  border-radius: var(--radius-control);
}
.seg button {
  padding: 3px 10px;
  font: inherit;
  font-size: var(--fs-caption);
  line-height: var(--lh-caption);
  color: var(--text-2);
  background: transparent;
  border: 0;
  border-radius: 6px;
  cursor: pointer;
}
.seg button.on {
  background: var(--surface);
  color: var(--text);
  font-weight: var(--fw-semibold);
  box-shadow: 0 0 0 1px var(--border);
}
.note {
  margin: 0;
  padding: var(--sp-1) 10px;
  font-size: var(--fs-caption);
  line-height: var(--lh-caption);
  color: var(--text-2);
}
.out {
  width: 100%;
  margin-top: 6px;
  font: inherit;
  font-size: var(--fs-table);
  color: var(--bad);
  background: transparent;
  border: 0;
  border-top: 1px solid var(--border);
  border-radius: 0 0 var(--radius-control) var(--radius-control);
  cursor: pointer;
}
</style>
