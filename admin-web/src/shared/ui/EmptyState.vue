<script setup lang="ts">
defineProps<{ title: string; description?: string }>()
</script>

<template>
  <div class="empty">
    <div
      v-if="$slots['icon']"
      class="icon"
      aria-hidden="true"
    >
      <slot name="icon" />
    </div>
    <p class="title">
      {{ title }}
    </p>
    <p
      v-if="description"
      class="desc"
    >
      {{ description }}
    </p>
    <div
      v-if="$slots['actions']"
      class="actions"
    >
      <slot name="actions" />
    </div>
  </div>
</template>

<style scoped>
.empty {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 8px;
  padding: 32px 16px;
  text-align: center;
}
.title {
  margin: 0;
  font-size: 16px;
  line-height: 24px;
  font-weight: 600;
  color: var(--text);
}
.desc {
  margin: 0;
  color: var(--text-2);
}
.icon {
  font-size: 28px;
  color: var(--muted);
}
.actions {
  margin-top: 8px;
}
</style>
