import { reactive } from "vue";
import type { Memo } from "../api";

/** §16 推送弹窗（全局一个，PushDialog.vue 渲染）；changed 自增 = 有条目已转为禅道任务，列表据此刷新 */
export const pushAsk = reactive({ open: false, memo: null as Memo | null, changed: 0 });

export function askPush(m: Memo) {
  Object.assign(pushAsk, { open: true, memo: m });
}
