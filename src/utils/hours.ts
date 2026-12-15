import { reactive } from "vue";
import { ElMessage } from "element-plus";
import { openUrl } from "@tauri-apps/plugin-opener";
import { isZentaoTask, setMemoStatus, SOURCE_LABEL, WB_REJECTED, type Memo } from "../api";

/** 第 5 步：完成禅道任务时的“本次消耗工时”弹窗（全局一个，HoursDialog.vue 渲染） */
export const hoursAsk = reactive({
  open: false,
  name: "",
  error: "",
  value: 0,
  resolve: null as null | ((h: number | null) => void),
});

/** 弹窗问工时；取消返回 null（调用方不改状态） */
export function askHours(m: Pick<Memo, "title" | "external_id">, error = ""): Promise<number | null> {
  hoursAsk.resolve?.(null);
  return new Promise((resolve) => {
    Object.assign(hoursAsk, { open: true, name: `#${m.external_id ?? ""} ${m.title}`, error, value: 0, resolve });
  });
}

export function closeHours(h: number | null) {
  const r = hoursAsk.resolve;
  Object.assign(hoursAsk, { open: false, resolve: null });
  r?.(h);
}

/**
 * 同步条目改为已完成之后：禅道拒绝工时 → 带原因再弹工时窗，补填后重试回写（Q10）；
 * 其他回写失败只提示（列表显示 ⚠，下次同步重试）。返回最新条目
 */
export async function afterDone(m: Memo): Promise<Memo> {
  if (m.source === "local" || m.status !== "done") return m;
  while (isZentaoTask(m) && m.sync_error.startsWith(WB_REJECTED)) {
    const h = await askHours(m, m.sync_error);
    if (h == null) {
      ElMessage.warning("已在本地完成，禅道还未完成；点 ⚠ 可补填工时重试");
      return m;
    }
    m = await setMemoStatus(m.id, "done", h);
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
