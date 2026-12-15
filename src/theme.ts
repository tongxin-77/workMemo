import { ref, watch } from "vue";
import { isDark, parseMode, THEME_KEY } from "./utils/theme";

// 跟随系统时监听 prefers-color-scheme；WebView2 随 Windows 应用主题变化（无系统标题栏也一样）
const mq = window.matchMedia("(prefers-color-scheme: dark)");
export const theme = ref(parseMode(localStorage.getItem(THEME_KEY)));

function apply() {
  document.documentElement.classList.toggle("dark", isDark(theme.value, mq.matches));
}
apply();
mq.addEventListener("change", apply);
watch(theme, (m) => {
  localStorage.setItem(THEME_KEY, m);
  apply();
});
