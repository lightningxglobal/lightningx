<script setup lang="ts">
import { ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { useI18n } from 'vue-i18n'
import { Button, ErrorBoundary } from '../shared/ui/index.ts'
import { useModal } from '../shared/ui/useModal.ts'
import { useSessionStore } from '../stores/session.ts'
import { isRouteHidden } from './router.ts'
import { sanitizeNext } from './safeNext.ts'
import SideNav from './SideNav.vue'
import TopBar from './TopBar.vue'
import { useViewport } from './useViewport.ts'

const { t } = useI18n()
const route = useRoute()
const router = useRouter()
const session = useSessionStore()
const { mode } = useViewport()

const sidebarOpen = ref(false) // 768–1279：可折叠，默认收起
const drawerOpen = ref(false) // <768：抽屉
const drawerRoot = ref<HTMLElement | null>(null)
const { onKeydown } = useModal(drawerOpen, drawerRoot, () => {
  drawerOpen.value = false
})

function toggleMenu() {
  if (mode.value === 'narrow') drawerOpen.value = !drawerOpen.value
  else sidebarOpen.value = !sidebarOpen.value
}

watch(
  () => route.fullPath,
  () => {
    drawerOpen.value = false
  },
)

// 会话结束（退出、空闲、后台不认令牌）：回登录页；显式退出不带 next。
watch(
  () => session.authenticated,
  (ok) => {
    if (ok) return
    const next = session.endedReason === 'logout' ? null : sanitizeNext(route.fullPath, router)
    void router.replace(next ? { name: 'login', query: { next } } : { name: 'login' })
  },
)

// 会话中 whoami 被刷新（如 2014 后重取）：已打开的页面若因档位降级而被隐藏，立即重定向到 forbidden。
watch(
  () => session.whoami,
  () => {
    if (session.authenticated && route.name !== 'forbidden' && isRouteHidden(route.meta, session)) {
      void router.replace({ name: 'forbidden', query: { from: route.path } })
    }
  },
)
</script>

<template>
  <div
    class="shell"
    :class="`m-${mode}`"
    data-testid="app-shell"
  >
    <aside
      v-if="mode === 'wide' || (mode === 'mid' && sidebarOpen)"
      class="side"
    >
      <SideNav />
    </aside>
    <div
      v-if="mode === 'narrow' && drawerOpen"
      class="scrim"
      data-testid="nav-drawer-scrim"
      @mousedown.self="drawerOpen = false"
    >
      <div
        ref="drawerRoot"
        class="panel"
        role="dialog"
        aria-modal="true"
        :aria-label="t('nav.label')"
        tabindex="-1"
        data-testid="nav-drawer"
        @keydown="onKeydown"
      >
        <SideNav @navigate="drawerOpen = false" />
      </div>
    </div>
    <div class="col">
      <TopBar
        :show-menu-button="mode !== 'wide'"
        :menu-open="mode === 'narrow' ? drawerOpen : sidebarOpen"
        @menu="toggleMenu"
        @logout="session.logout()"
      />
      <main
        class="content"
        data-testid="content"
      >
        <!-- 按路径而不是完整地址换键：只改查询参数（排序、分页、搜索）不能让页面重挂载、丢掉已取的数据。 -->
        <ErrorBoundary :key="route.path">
          <RouterView />
          <template #fallback="{ reset }">
            <div class="fail">
              <h2>{{ t('errorBoundary.title') }}</h2>
              <p>{{ t('errorBoundary.body') }}</p>
              <Button @click="reset">
                {{ t('errorBoundary.retry') }}
              </Button>
            </div>
          </template>
        </ErrorBoundary>
      </main>
    </div>
  </div>
</template>

<style scoped>
.shell {
  display: flex;
  min-height: 100vh;
  background: var(--bg);
  color: var(--text);
}
.side {
  position: sticky;
  top: 0;
  flex: 0 0 var(--sidebar-width);
  width: var(--sidebar-width);
  height: 100vh;
  overflow-y: auto;
  background: var(--surface);
  border-right: 1px solid var(--hairline);
}
.col {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
}
.content {
  flex: 1;
  width: 100%;
  max-width: calc(var(--page-max) + 2 * var(--page-gutter));
  margin: 0 auto;
  padding: var(--sp-8) var(--page-gutter) var(--sp-12);
}
.scrim {
  position: fixed;
  inset: 0;
  z-index: 100;
  background: var(--scrim);
}
.panel {
  width: min(var(--sidebar-width), 85vw);
  height: 100%;
  overflow-y: auto;
  background: var(--surface);
  border-right: 1px solid var(--border);
}
.fail {
  padding: var(--sp-6);
  background: var(--bad-bg);
  color: var(--bad);
  border-radius: var(--radius-card);
}
</style>
