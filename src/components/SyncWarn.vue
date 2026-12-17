<script setup lang="ts">
import { computed } from "vue";
import { isZentaoTask, WB_NO_HOURS, WB_REJECTED, type Memo } from "../api";

// 第 5 步：sync_error 非空时显示 ⚠，悬停看原因；禅道拒绝工时的可点击补填重试（Q10）
const props = defineProps<{ memo: Memo }>();
const emit = defineEmits<{ retry: [] }>();
// §16：推送时已完成、还没填工时的同样可点击补填
const retryable = computed(() => isZentaoTask(props.memo) && [WB_REJECTED, WB_NO_HOURS].some((p) => props.memo.sync_error.startsWith(p)));
const tip = computed(() => {
  const e = props.memo.sync_error;
  if (retryable.value) return `${e}\n点击补填工时并重试`;
  if (props.memo.pending_writeback) return `${e}\n下次同步会自动重试`;
  return e;
});
</script>

<template>
  <button v-if="memo.sync_error && retryable" class="warn act" :title="tip" :aria-label="'同步异常：' + tip" @click.stop="emit('retry')">⚠</button>
  <span v-else-if="memo.sync_error" class="warn" :title="tip" :aria-label="'同步异常：' + tip" @click.stop>⚠</span>
</template>
