---
name: release
description: 发布 workMemo 新版本到 GitHub Release：维护 CHANGELOG、同步版本号、本机构建签名的 NSIS 安装包、生成自动更新清单 latest.json、提交打标签并上传。用户说“发布 / 发版 / release / 发布 0.x.y”时使用。
---

# 发布 workMemo

照 Tether 的发布方式：本机构建、`gh release create` 手动上传，不用 CI。

参数：目标版本号（如 `0.1.1`）。未给出时默认 patch；只有大变动（数据库不兼容、大范围改版等）才建议 minor，向用户确认后再继续。

## 规则

- 提交说明、标签说明、release 说明中**不得出现 Claude 相关署名或文字**（不加 Co-Authored-By，不写“Generated with …”）。
- 只在 `main` 上发布；工作区有与发版无关的未提交改动时先问用户。
- gh 在 Bash 中可能不在 PATH：先 `export PATH="$PATH:/c/Program Files/GitHub CLI"`。仓库为 `tongxin-77/workMemo`。
- 正在运行的安装版不影响构建，**不要结束它**；不要按映像名结束任何进程。
- 更新签名私钥（`%USERPROFILE%\.tauri\workmemo.key`）与其密码（凭据管理器 `workmemo-updater-signing`）**不得出现在命令行、输出、日志或提交中**；不要读取或打印私钥内容。
- release **不能是 draft 或 prerelease**：客户端只从 `releases/latest` 取 `latest.json`。安装包与 `latest.json` 在同一次 `gh release create` 中上传。

## 一次性准备（由用户本人执行）

workMemo 用**独立的**更新签名密钥，不复用 Tether 的 `tether.key`：两个应用互相隔离，一方泄露或丢失不波及另一方。

在 PowerShell 中：

```powershell
npx tauri signer generate -w "$env:USERPROFILE\.tauri\workmemo.key"   # 按提示设置密码；生成 workmemo.key 与 workmemo.key.pub
cmdkey /generic:workmemo-updater-signing /user:workmemo /pass          # 把私钥密码存入 Windows 凭据管理器（交互输入，不进命令历史）
Get-Content "$env:USERPROFILE\.tauri\workmemo.key.pub" -Raw            # 公钥（可公开）
```

1. 把公钥内容（一整行 base64）填入 `src-tauri/tauri.conf.json` 的 `plugins.updater.pubkey`，替换占位符 `REPLACE_WITH_WORKMEMO_UPDATER_PUBKEY`，提交。
2. 把 `workmemo.key` 与密码备份到密码管理器。**丢失后已安装的版本再也无法自动更新**（只能手动下载安装新版）。
3. 检查：`cmdkey /list:workmemo-updater-signing` 能列出该凭据。

## 步骤

1. **检查**：`git status`、`git log origin/main..`、`git tag`；确认目标版本的标签不存在。
   - 确认签名就绪：`%USERPROFILE%\.tauri\workmemo.key` 存在（只用 `test -f`，不读内容）；凭据存在：在 PowerShell 中 `cmdkey /list:workmemo-updater-signing`（Git Bash 中需 `MSYS_NO_PATHCONV=1`）；`src-tauri/tauri.conf.json` 的 `plugins.updater.pubkey` 不是占位符 `REPLACE_WITH_WORKMEMO_UPDATER_PUBKEY`。任一缺失则停止，按上面“一次性准备”让用户处理。
2. **CHANGELOG.md**（Keep a Changelog 格式，只有中文）：
   - 把 `## [未发布]` 下的条目移到新段 `## [X.Y.Z] - YYYY-MM-DD`（今天日期），`[未发布]` 保留为空段。首次发布 0.1.0 时只把该段日期改为今天。
   - `[未发布]` 为空时，根据上一个标签以来的 `git log` 与改动整理条目，按 新增 / 变更 / 修复 / 移除 分组，写给用户看的功能描述而非提交流水；整理好先给用户过目。
   - 更新说明在客户端对话框中按**纯文本**显示，条目写短句，不依赖 Markdown 渲染。
   - 更新文末链接：`[未发布]` 比较 `vX.Y.Z...HEAD`，新增 `[X.Y.Z]` 指向 `releases/tag/vX.Y.Z`。
3. **版本号**同步改为 X.Y.Z（三处一致）：`package.json`、`src-tauri/tauri.conf.json`、`src-tauri/Cargo.toml`（`[package] version`）。`src-tauri/Cargo.lock` 与 `package-lock.json` 中本包的版本在构建 / `npm install` 时随之更新，一并提交。
4. **构建**（后台运行，较慢）：`npm run tauri build`。`scripts/tauri.mjs` 自动读取私钥与凭据并签名。首次构建或清理 target 后会下载约 130 MB 的 sherpa-onnx 静态库，直连慢时用代理或预先下载，见 `docs/design.md` 19.8。成功后应有：
   - `src-tauri/target/release/bundle/nsis/workmemo_X.Y.Z_x64-setup.exe`
   - `src-tauri/target/release/bundle/nsis/workmemo_X.Y.Z_x64-setup.exe.sig`（缺失说明未签名，停止并报告）
   - 失败则停止并报告。
5. **生成更新清单与说明**（写到 scratchpad，不放进仓库）：
   ```sh
   node scripts/latest-json.mjs X.Y.Z <scratchpad>/latest.json
   node scripts/latest-json.mjs --release-notes X.Y.Z <scratchpad>/notes.md
   ```
   - `latest.json` 的 `notes` 取 CHANGELOG.md 中 X.Y.Z 及更早各版本段；`notes.md` 只含该版本段，作 release 说明。
6. **提交与标签**：
   ```sh
   git add CHANGELOG.md package.json package-lock.json src-tauri/tauri.conf.json src-tauri/Cargo.toml src-tauri/Cargo.lock
   git commit -m "发布 X.Y.Z"
   git tag -a vX.Y.Z -m "vX.Y.Z"
   git push origin main vX.Y.Z
   ```
7. **发布**（正式 release，`--latest`，不加 `--draft` / `--prerelease`）：
   ```sh
   gh release create vX.Y.Z \
     src-tauri/target/release/bundle/nsis/workmemo_X.Y.Z_x64-setup.exe \
     src-tauri/target/release/bundle/nsis/workmemo_X.Y.Z_x64-setup.exe.sig \
     <scratchpad>/latest.json \
     --repo tongxin-77/workMemo --title "vX.Y.Z" --notes-file <scratchpad>/notes.md --latest
   ```
8. **验证**：
   - `gh release view vX.Y.Z --repo tongxin-77/workMemo --json assets,body,isDraft,isPrerelease`：安装包、`.sig` 与 `latest.json` 均已上传、说明正确、非 draft / prerelease。
   - `curl -sL https://github.com/tongxin-77/workMemo/releases/latest/download/latest.json`：`version` 为 X.Y.Z，`signature` 与本地 `.sig` 内容一致，`url` 指向本次安装包。
   - `curl -sIL <url>` 最终状态为 200（安装包可下载）。
   - `git log -1 --format=%B | grep -i claude` 应无输出。

## 汇报

给出 release 链接、安装包名与大小、提交与标签、latest 端点验证结果；如实说明哪些功能未经手动测试。
