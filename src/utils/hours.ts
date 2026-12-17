import { reactive } from "vue";
import { ElMessage } from "element-plus";
import { openUrl } from "@tauri-apps/plugin-opener";
import { aiPrefillFinish, isZentaoTask, setMemoStatus, SOURCE_LABEL, WB_NO_HOURS, WB_REJECTED, type Memo } from "../api";

/** 完成弹窗的结果：本次消耗工时与完成说明（空 = 用固定备注） */
export interface Finish {
  hours: number;
  comment: string;
}

/**
 * 第 5 步：完成禅道任务时的“本次消耗工时”弹窗（全局一个，HoursDialog.vue 渲染）。
 * §15：打开时 AI 预填工时与完成说明（loading 期间可直接填写；用户改过的字段不被覆盖），basis 为“依据：…”
 */
export const hoursAsk = reactive({
  open: false,
  name: "",
  error: "",
  value: 0 as number | string,
  comment: "",
  basis: "",
  loading: false,
  /** 用户已手动改过（预填结果晚到时不覆盖） */
  touched: { value: false, comment: false },
  seq: 0,
  resolve: null as null | ((f: Finish | null) => void),
});

async function prefill(id: number) {
  const seq = ++hoursAsk.seq;
  hoursAsk.loading = true;
  try {
    const p = await aiPrefillFinish(id);
    if (seq !== hoursAsk.seq || !hoursAsk.open) return;
    if (!hoursAsk.touched.value) hoursAsk.value = p.hours;
    if (!hoursAsk.touched.comment && p.comment) hoursAsk.comment = p.comment;
    hoursAsk.basis = p.basis;
  } catch (e) {
    if (seq === hoursAsk.seq) hoursAsk.basis = `预填失败：${e}`;
  } finally {
    if (seq === hoursAsk.seq) hoursAsk.loading = false;
  }
}

/** 弹窗问工时与完成说明；取消返回 null（调用方不改状态）。什么都不会自动提交 */
export function askHours(m: Pick<Memo, "id" | "title" | "external_id">, error = ""): Promise<Finish | null> {
  hoursAsk.resolve?.(null);
  const p = new Promise<Finish | null>((resolve) => {
    Object.assign(hoursAsk, { open: true, name: `#${m.external_id ?? ""} ${m.title}`, error, value: 0, comment: "", basis: "", touched: { value: false, comment: false }, resolve });
  });
  prefill(m.id);
  return p;
}

export function closeHours(f: Finish | null) {
  const r = hoursAsk.resolve;
  Object.assign(hoursAsk, { open: false, resolve: null, loading: false });
  hoursAsk.seq++;
  r?.(f);
}

/**
 * 同步条目改为已完成之后：禅道拒绝工时 → 带原因再弹工时窗，补填后重试回写（Q10）；
 * 其他回写失败只提示（列表显示 ⚠，下次同步重试）。返回最新条目
 */
export async function afterDone(m: Memo): Promise<Memo> {
  if (m.source === "local" || m.status !== "done") return m;
  // §16：推送时已完成、还没填工时（WB_NO_HOURS）与禅道拒绝同样补填重试
  while (isZentaoTask(m) && (m.sync_error.startsWith(WB_REJECTED) || m.sync_error.startsWith(WB_NO_HOURS))) {
    const f = await askHours(m, m.sync_error);
    if (f == null) {
      ElMessage.warning("已在本地完成，禅道还未完成；点 ⚠ 可补填工时重试");
      return m;
    }
    m = await setMemoStatus(m.id, "done", f.hours, f.comment);
  }
  const src = SOURCE_LABEL[m.source];
  if (m.sync_error && m.pending_writeback) ElMessage.warning(`已在本地完成；${m.sync_error}。下次同步会重试`);
  else if (!m.pending_writeback) ElMessage.success(`已完成，已回写${src}`);
  return m;
}

/** 点击来源小标：用系统默认浏览器打开远端条目 */
export async function openExternal(url: string | null) {
  if (!url || !/^https?:\/\//i.test(url)) return ElMessage.warning("没有可打开的链接");
  try {
    await openUrl(url);
  } catch (e) {
    ElMessage.error(`打开链接失败：${e}`);
  }
}
