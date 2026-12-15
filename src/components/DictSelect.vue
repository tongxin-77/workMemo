<script setup lang="ts">
import { computed, ref } from "vue";
import { ElMessage, ElMessageBox } from "element-plus";
import { dict, saveDictItem, type DictKind } from "../api";

/**
 * 3.5 项目 / 提出人可搜索下拉（设计文档 10.2）：选项为启用清单（人员按名称和别名搜索），
 * 当前值是停用项时仍显示（标“已停用”）；输入清单外名称时末尾出现“加入清单”，确认后新建并选中。
 */
const props = defineProps<{ modelValue: number | null; kind: DictKind; id?: string; placeholder?: string }>();
const emit = defineEmits<{ "update:modelValue": [number | null] }>();

const query = ref("");
const what = computed(() => (props.kind === "project" ? "项目" : "人员"));

const options = computed(() => {
  const q = query.value.trim();
  return dict[props.kind].filter(
    (d) =>
      (d.active || d.id === props.modelValue) &&
      (!q || d.name.includes(q) || d.aliases.split(",").some((a) => a && a.includes(q))),
  );
});
/** 清单里没有同名启用项时，提供“加入清单” */
const newName = computed(() => {
  const q = query.value.trim();
  return q && !dict[props.kind].some((d) => d.active && d.name === q) ? q : "";
});

async function onChange(v: number | string | null | undefined) {
  if (typeof v !== "string") return emit("update:modelValue", v ?? null);
  try {
    await ElMessageBox.confirm(`『${v}』不在${what.value}清单中，加入清单？`, `加入${what.value}清单`, {
      confirmButtonText: "加入",
      cancelButtonText: "取消",
    });
  } catch {
    return emit("update:modelValue", props.modelValue);
  }
  try {
    const item = await saveDictItem(props.kind, { name: v, active: true });
    emit("update:modelValue", item.id);
  } catch (e) {
    ElMessage.error(String(e));
  }
}
</script>

<template>
  <el-select
    :id="id"
    class="dsel"
    :model-value="modelValue ?? undefined"
    filterable
    clearable
    default-first-option
    :filter-method="(q: string) => (query = q)"
    :placeholder="placeholder ?? `选择或输入${what}`"
    :no-data-text="`${what}清单为空，输入名称即可加入`"
    popper-class="dsel-pop"
    @change="onChange"
    @visible-change="(v: boolean) => !v && (query = '')"
  >
    <el-option v-for="d in options" :key="d.id" :value="d.id" :label="d.active ? d.name : `${d.name}（已停用）`">
      <span class="dsel-name">{{ d.name }}</span>
      <span v-if="d.aliases" class="dsel-sub">{{ d.aliases.replace(/,/g, "、") }}</span>
      <span v-if="!d.active" class="dsel-sub">已停用</span>
    </el-option>
    <el-option v-if="newName" :key="'new:' + newName" :value="newName" :label="newName" class="dsel-new">
      ＋ 加入清单：{{ newName }}
    </el-option>
  </el-select>
</template>

<style>
.dsel { width: 100%; }
.dsel .el-select__wrapper { min-height: 34px; border-radius: var(--r-sm); background: var(--field); box-shadow: inset 0 0 0 1px rgba(var(--c-ink), 0.14); padding: 0 10px; font-size: 14px; }
.dsel .el-select__wrapper:hover { box-shadow: inset 0 0 0 1px rgba(var(--c-ink), 0.26); }
.dsel .el-select__wrapper.is-focused { box-shadow: inset 0 0 0 1px var(--accent), 0 0 0 3px rgba(var(--c-accent), 0.14); }
.dsel .el-select__input:focus-visible { outline: none; }
.dsel .el-select__placeholder { color: var(--ink); }
.dsel .el-select__placeholder.is-transparent { color: var(--ink-3); }
.dsel-pop.el-popper { border-radius: var(--r-md); }
.dsel-pop .el-select-dropdown__item { display: flex; align-items: center; gap: 8px; }
.dsel-sub { font-size: 12px; color: var(--ink-3); font-weight: 400; }
.dsel-pop .el-select-dropdown__item.dsel-new { color: var(--accent); border-top: 1px solid var(--line); }
.filled .dsel .el-select__wrapper, .dsel.filled .el-select__wrapper { background: linear-gradient(0deg, rgba(var(--c-lilac), 0.07), rgba(var(--c-lilac), 0.07)), var(--field); }
</style>
