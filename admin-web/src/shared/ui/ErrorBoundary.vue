<script setup lang="ts">
import { onErrorCaptured, ref } from 'vue'

// 子树的渲染／生命周期错误只影响自己：显示 fallback 插槽，不向上传播、不整页崩溃。
const emit = defineEmits<{ error: [err: unknown] }>()
const error = ref<unknown>(null)
const failed = ref(false)

onErrorCaptured((err) => {
  error.value = err
  failed.value = true
  emit('error', err)
  return false
})

function reset() {
  error.value = null
  failed.value = false
}
</script>

<template>
  <div
    v-if="failed"
    role="alert"
    class="eb"
  >
    <slot
      name="fallback"
      :error="error"
      :reset="reset"
    />
  </div>
  <slot v-else />
</template>
