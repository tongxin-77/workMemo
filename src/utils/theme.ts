/** 外观模式：跟随系统（默认）/ 浅色 / 深色；存 localStorage。index.html 的内联脚本按同样规则在挂载前加 dark 类 */
export type ThemeMode = "system" | "light" | "dark";

export const THEME_KEY = "workmemo.theme";
export const THEME_LABEL: Record<ThemeMode, string> = { system: "跟随系统", light: "浅色", dark: "深色" };

export const parseMode = (v: string | null): ThemeMode => (v === "light" || v === "dark" ? v : "system");
/** 导航栏按钮的循环顺序：系统 → 浅色 → 深色 */
export const nextMode = (m: ThemeMode): ThemeMode => (m === "system" ? "light" : m === "light" ? "dark" : "system");
export const isDark = (m: ThemeMode, systemDark: boolean) => m === "dark" || (m === "system" && systemDark);
