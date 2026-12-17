import { computed, ref } from 'vue'
import { defineStore } from 'pinia'
import { ApiError, ERR_AUTH_FAILED, ERR_FORBIDDEN } from '../api/client.ts'
import { useApi } from '../api/index.ts'
import type { Whoami } from '../api/types.ts'
import type { FeatureTier } from '../api/generated/features.ts'

// 令牌只在内存（本 store 的 ref）：不写任何浏览器存储（本地、会话、索引库、cookie），不进 URL，不进日志。
export const DEFAULT_IDLE_MS = 15 * 60 * 1000

// 只有用户输入事件重置空闲计时；定时刷新、网络请求都不算。
const INPUT_EVENTS = ['keydown', 'pointerdown', 'mousedown', 'touchstart', 'wheel', 'input'] as const

export type LoginErrorKind = 'auth_failed' | 'unreachable' | 'unexpected'
export interface LoginError {
  kind: LoginErrorKind
  code?: number
  requestId?: string
}
export type EndReason = 'logout' | 'idle' | 'auth'

function classify(e: unknown): LoginError {
  if (e instanceof ApiError) {
    if (e.errCode === ERR_AUTH_FAILED) return { kind: 'auth_failed' }
    return { kind: 'unexpected', code: e.errCode, requestId: e.requestId }
  }
  // 连不上与回了非信封体（如代理的 502 页）都按「后台不可达」。
  return { kind: 'unreachable' }
}

export const useSessionStore = defineStore('session', () => {
  const loginName = ref<string | null>(null)
  const logoutPending = ref(false)
  const whoami = ref<Whoami | null>(null)
  const loggingIn = ref(false)
  const error = ref<LoginError | null>(null)
  const endedReason = ref<EndReason | null>(null)
  const idleMs = ref(DEFAULT_IDLE_MS)
  // 会话代次：退出或重新登录就加一；刷新 whoami 的响应只在代次没变时才生效，避免旧响应覆盖新会话。
  let generation = 0
  let refreshing: Promise<void> | null = null

  const authenticated = computed(() => whoami.value !== null)
  const permissionSet = computed(() => new Set(whoami.value?.permissions ?? []))

  // 功能项档位：直接取 whoami.features（后端算好的），不用权限集合反推。目录里没有的功能项＝none（已隐藏）。
  const features = computed(() => new Map<string, FeatureTier>((whoami.value?.features ?? []).map((f) => [f.id, f.tier])))
  function tierOf(featureId: string): FeatureTier {
    return features.value.get(featureId) ?? 'none'
  }
  const canRead = (featureId: string): boolean => tierOf(featureId) !== 'none'
  const canWrite = (featureId: string): boolean => tierOf(featureId) === 'write'

  function has(permission: string): boolean {
    return permissionSet.value.has(permission)
  }
  // 空列表表示无权限要求。
  function hasAny(permissions: readonly string[]): boolean {
    return permissions.length === 0 || permissions.some(has)
  }

  let timer: ReturnType<typeof setTimeout> | null = null
  let listening = false

  function clearTimer() {
    if (timer !== null) clearTimeout(timer)
    timer = null
  }
  function arm() {
    clearTimer()
    timer = setTimeout(() => void logout('idle'), idleMs.value)
  }
  function onInput() {
    if (authenticated.value) arm()
  }
  function listen(on: boolean) {
    if (on === listening) return
    listening = on
    if (on) window.addEventListener('storage', onOtherSession)
    else window.removeEventListener('storage', onOtherSession)
    for (const ev of INPUT_EVENTS) {
      if (on) window.addEventListener(ev, onInput, { passive: true, capture: true })
      else window.removeEventListener(ev, onInput, { capture: true })
    }
  }

  const sessionChangeKey = 'admin.session.change'
  function onOtherSession(event: StorageEvent) {
    if (event.key === sessionChangeKey) end('auth')
  }
  function notifyOtherTabs() {
    try { localStorage.setItem(sessionChangeKey, crypto.randomUUID()) } catch { /* The server checks the actor on writes. */ }
  }
  function end(reason: EndReason) {
    generation += 1
    refreshing = null
    clearTimer()
    listen(false)
    loginName.value = null
    whoami.value = null
    error.value = null
    loggingIn.value = false
    endedReason.value = reason
  }

  async function login(candidate: string, password: string, bootstrap = false, code?: string): Promise<boolean> {
    if (loggingIn.value || logoutPending.value) return false
    loggingIn.value = true
    generation += 1
    refreshing = null
    error.value = null
    endedReason.value = null
    const operation = generation
    try {
      const expected = await useApi().signIn(candidate, password, bootstrap, code)
      if (operation !== generation) return false
      notifyOtherTabs()
      loginName.value = candidate
      const who = await useApi().whoami()
      if (operation !== generation) return false
      if (expected !== undefined && who.operator !== expected) {
        end('auth')
        return false
      }
      whoami.value = who
      loggingIn.value = false
      listen(true)
      arm()
      return true
    } catch (e) {
      if (operation !== generation) return false
      loginName.value = null
      whoami.value = null
      loggingIn.value = false
      error.value = classify(e)
      return false
    }
  }

  const logoutKey = 'admin.logout.pending'
  function markLogout(pending: boolean) {
    logoutPending.value = pending
    try {
      if (pending) localStorage.setItem(logoutKey, '1')
      else localStorage.removeItem(logoutKey)
    } catch { /* Storage may be disabled. The in-memory lock still applies. */ }
  }
  async function logout(reason: 'logout' | 'idle' = 'logout') {
    end(reason)
    notifyOtherTabs()
    markLogout(true)
    try {
      await useApi().signOut()
      markLogout(false)
    } catch (e) {
      if (e instanceof ApiError && e.errCode === ERR_AUTH_FAILED) markLogout(false)
      else error.value = classify(e)
    }
  }
  async function restore() {
    try { logoutPending.value = localStorage.getItem(logoutKey) === '1' } catch { /* Optional storage. */ }
    if (logoutPending.value) {
      await logout()
      return
    }
    try {
      whoami.value = await useApi().whoami()
      loginName.value = whoami.value.operator
      listen(true)
      arm()
    } catch (e) {
      if (classify(e).kind !== 'auth_failed') error.value = classify(e)
    }
  }

  // 重新拉取 whoami 刷新权限与档位；2013 清会话，其余失败保持原状（不凭猜测改档位）。
  function refreshWhoami(): Promise<void> {
    if (!authenticated.value) return Promise.resolve()
    if (refreshing) return refreshing
    const g = generation
    const run: Promise<void> = (async () => {
      try {
        const who = await useApi().whoami()
        if (g === generation && authenticated.value) {
          if (who.operator !== whoami.value?.operator) end('auth')
          else whoami.value = who
        }
      } catch (e) {
        // 旧会话的失败（含 2013）不许影响新会话。
        if (g === generation) handleApiError(e)
      }
    })().finally(() => {
      if (refreshing === run) refreshing = null
    })
    refreshing = run
    return run
  }

  // 已登录后任何请求回 2013：后台不再认这个令牌，清会话回登录。
  // 回 2014：权限可能在会话中被改，重新拉取 whoami（只刷新显隐，权威仍在后端）；仍返回 false。
  function handleApiError(e: unknown): boolean {
    if (e instanceof ApiError && e.errCode === ERR_AUTH_FAILED) {
      end('auth')
      return true
    }
    if (e instanceof ApiError && e.errCode === ERR_FORBIDDEN) void refreshWhoami()
    return false
  }

  function setIdleMs(ms: number) {
    idleMs.value = ms
    if (authenticated.value) arm()
  }

  return { loginName, logoutPending, restore, whoami, loggingIn, error, endedReason, idleMs, authenticated, features, tierOf, canRead, canWrite, has, hasAny, refreshWhoami, login, logout, handleApiError, setIdleMs }
})
