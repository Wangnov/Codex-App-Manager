<p align="center">
  <img src="./assets/banner.svg" alt="Codex App Manager — 一键装好官方 Codex,持续最新" width="100%">
</p>

<p align="center">
  <img src="./assets/logo.png" width="200" alt="Codex App Manager logo">
</p>

<h1 align="center">Codex App Manager</h1>

<p align="center">
  跨平台桌面客户端 —— 一键安装、增量更新、干净卸载官方 Codex 桌面应用,自带国内可达的自更新。<br>
  A cross-platform desktop client to install, incrementally update, and cleanly uninstall the official Codex desktop app — with built-in, China-reachable self-update.
</p>

<p align="center">
  <a href="https://codexapp.agentsmirror.com"><img src="https://img.shields.io/badge/website-codexapp.agentsmirror.com-7c83ff" alt="Official website"></a>
  <a href="https://github.com/Wangnov/Codex-App-Manager/releases/latest"><img src="https://img.shields.io/github/downloads/Wangnov/Codex-App-Manager/total?logo=github&label=GitHub%20downloads&color=2ea44f" alt="GitHub release downloads (mirror downloads not counted)"></a>
  <a href="https://github.com/Wangnov/Codex-App-Manager/stargazers"><img src="https://img.shields.io/github/stars/Wangnov/Codex-App-Manager?logo=github&label=stars&color=f5c518" alt="GitHub stars"></a>
  <a href="https://github.com/Wangnov/Codex-App-Manager/releases/latest"><img src="https://img.shields.io/github/v/release/Wangnov/Codex-App-Manager?logo=github&label=release" alt="Latest release"></a>
  <a href="https://github.com/Wangnov/Codex-App-Manager/releases/latest"><img src="https://img.shields.io/github/release-date/Wangnov/Codex-App-Manager?label=updated&logo=github" alt="Latest update time"></a>
  <a href="https://github.com/Wangnov/Codex-App-Manager/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/Wangnov/Codex-App-Manager/ci.yml?branch=main&label=CI&logo=githubactions" alt="CI workflow"></a>
  <a href="https://github.com/Wangnov/Codex-App-Manager/releases/latest"><img src="https://img.shields.io/badge/self--update-R2%20%2B%20IHEP%20S3-2ea44f" alt="Self-update via R2 + IHEP S3"></a>
  <a href="https://github.com/Wangnov/Codex-App-Manager/releases/latest"><img src="https://img.shields.io/badge/macOS-arm64%20%7C%20x64-000000?logo=apple" alt="macOS arm64 and x64"></a>
  <a href="https://github.com/Wangnov/Codex-App-Manager/releases/latest"><img src="https://img.shields.io/badge/Windows-x64-0078d4?logo=windows" alt="Windows x64"></a>
  <a href="https://v2.tauri.app/"><img src="https://img.shields.io/badge/Tauri-v2-24C8DB?logo=tauri&logoColor=white" alt="Tauri v2"></a>
  <a href="./LICENSE"><img src="https://img.shields.io/badge/License-MIT-blue" alt="MIT License"></a>
</p>

<p align="center">
  <a href="https://codexapp.agentsmirror.com"><b>官网 · Official Website</b></a> · <a href="https://codexapp.agentsmirror.com/terms/">服务条款 · Terms of Service</a> · <a href="docs/code-signing-policy.md">代码签名政策 · Code signing policy</a> · <a href="docs/privacy.md">隐私政策 · Privacy policy</a> · <a href="#readme-cn">中文</a> · <a href="#readme-en">English</a>
</p>

---

<!-- ⬇ 赞助商 SPONSOR(最顶部,中英双语共享) -->
<div align="center">
<table>
  <tr>
    <td align="center" width="170">
      <a href="https://duckcoding.ai"><img src="./assets/sponsor-duckcoding.jpg" alt="DuckCoding" width="108"></a>
    </td>
    <td width="560">
      <b>本项目由 <a href="https://duckcoding.ai">DuckCoding</a> 赞助支持</b><br>
      为 Claude Code / Codex / Gemini CLI 提供按量计费的 API 中转服务。<br>
      <b>Sponsored by <a href="https://duckcoding.ai">DuckCoding</a></b> — a pay-as-you-go API relay for Claude Code / Codex / Gemini CLI.
    </td>
  </tr>
</table>
</div>

---

<a id="readme-cn"></a>

# 中文

`Codex App Manager` 是官方 OpenAI Codex 桌面应用的**安装 / 更新 / 卸载管理器**:在本机检测已安装的 Codex,规划并执行安装、增量更新与干净卸载,并提供一键启动。它消费上游 [codex-app-mirror](https://github.com/Wangnov/codex-app-mirror) 的镜像与 Sparkle 更新源来管理 Codex 本体(payload),同时**自身**也通过一套国内可达的镜像完成自更新。Manager 不构建、不修改 Codex,只做"安装与更新"这层客户端体验。

## 能力一览

| 能力 | 说明 |
|---|---|
| 🧭 **一站式管理** | 检测本机 Codex 安装状态,规划安装 / 更新 / 卸载,一键启动 Codex |
| 🔄 **增量更新(macOS)** | 消费 codex-app-mirror 的 Sparkle appcast,只下载版本间的 **delta 差量**,EdDSA 签名字节级校验,失败自动回滚 |
| 🪟 **Windows** | MSIX / 便携版安装与暂存更新,安装后做 MSIX 健康检查并对被裁剪的系统给出提示 |
| 🆕 **应用自更新** | Manager 自身经 **R2(全球)+ IHEP S3(国内)** 镜像更新,GitHub 兜底;更新签名签的是字节,镜像逐字节复制后依旧有效 |
| 🌏 **国内可达** | 自更新与 payload 下载共用同一条镜像短链,按地域自动选路(国内 IHEP / 海外 R2),对用户透明 |
| 🎨 **温润材质 UI** | OKLCH 配色、材质质感、明暗双主题精雕,GSAP 编排的入场与转场动效 |
| 🌐 **11 种语言** | 跟随系统语言自动选择,含阿拉伯语 RTL |
| 🍎 **签名状态透明** | macOS 走 Developer ID 签名 + Apple 公证;Windows 安装器当前无 Authenticode 代码签名,自更新包有 Tauri updater 签名 |

## 下载与安装

> [!IMPORTANT]
> **开源免费与防骗声明**：本项目完全免费开源，没有任何公众号关注回复获取密码、付费门槛或第三方捆绑软件；请务必仅从官方 GitHub 仓库（`Wangnov/Codex-App-Manager`）或本页提供的 `codexapp.agentsmirror.com` 官方镜像下载，并对照 Release 中的 `SHA256SUMS` 校验文件完整性。

### macOS —— Homebrew(推荐)

```bash
brew install --cask wangnov/tap/codex-app-manager
```

### 直接下载

到 [最新 GitHub Release](https://github.com/Wangnov/Codex-App-Manager/releases/latest) 下载(全球),或用 **agentsmirror 镜像直链**(国内免梯子,Cloudflare Worker 按地域选路:中国大陆走 IHEP、海外走 R2):

| 平台 | 文件 | 镜像直链 |
|---|---|---|
| Apple Silicon Mac | `CodexAppManager_aarch64.dmg` | [⤓ 镜像下载](https://codexapp.agentsmirror.com/manager/latest/CodexAppManager_aarch64.dmg) |
| Intel Mac | `CodexAppManager_x86_64.dmg` | [⤓ 镜像下载](https://codexapp.agentsmirror.com/manager/latest/CodexAppManager_x86_64.dmg) |
| Windows x64 | `CodexAppManager_x64-setup.exe` | [⤓ 镜像下载](https://codexapp.agentsmirror.com/manager/latest/CodexAppManager_x64-setup.exe) |
| Windows ARM64 | `CodexAppManager_arm64-setup.exe` | [⤓ 镜像下载](https://codexapp.agentsmirror.com/manager/latest/CodexAppManager_arm64-setup.exe) |

macOS 版本经 **Developer ID 签名 + Apple 公证**,首次打开不会被 Gatekeeper 拦截。Windows 安装器(`CodexAppManager_x64-setup.exe` / `CodexAppManager_arm64-setup.exe`)当前**没有 Authenticode 代码签名**,首次运行可能出现 SmartScreen 提示;应用内自更新使用的 Tauri updater 签名只校验下载字节,不代表 Windows 发行者信任。SignPath Foundation 申请已不再推进,项目已改为规划付费云 HSM 证书方案,在证书真正配置并验证前,当前下载不得被描述为已签名。详情见 [代码签名政策](docs/code-signing-policy.md)与 [Windows signing and verification](docs/windows-signing.md)。

下载后建议用同一 GitHub Release 的 `SHA256SUMS` 核验文件。Windows 可用 PowerShell,macOS 可用 `shasum`:

```powershell
Get-FileHash .\CodexAppManager_x64-setup.exe -Algorithm SHA256
# 或 ARM64:
Get-FileHash .\CodexAppManager_arm64-setup.exe -Algorithm SHA256
```

```bash
shasum -a 256 CodexAppManager_aarch64.dmg
```

镜像直链恒指向**最新版**——`/manager/latest/` 由 Cloudflare Worker 自动解析到当前发布,无需随版本更新;装好后 Manager 还会通过**应用内自更新**保持最新(见下)。

> 安装 Manager 后,真正的 Codex 桌面应用由 Manager 负责安装与更新——你不需要单独去下载 Codex 本体。

## 应用自更新(Manager 自身)

Manager 内置 Tauri updater,按以下顺序检查自身新版本:

1. `https://codexapp.agentsmirror.com/manager/latest.json` —— 自有镜像,**全球走 R2、中国大陆自动分流到 IHEP S3**
2. `https://github.com/Wangnov/Codex-App-Manager/releases/latest/download/latest.json` —— GitHub 兜底

`latest.json` 里的签名签的是**安装包字节**而非 URL,镜像只是逐字节复制并改写下载地址,所以签名始终有效。每次正式发版,CI 会自动把产物与改写后的 `latest.json` 同步到两套镜像(安装包置于 `…/manager/<版本>/…` 的版本化路径,长缓存安全;`latest.json` 在固定根路径短缓存),因此**无需依赖 GitHub 也能自更新**——这对国内网络尤其重要。

## 管理与更新 Codex 本体

Manager 通过上游镜像管理 Codex 桌面应用本体:

- **macOS**:读取镜像的 Sparkle appcast(arm64 / x64),对照本机已装版本规划更新,优先下载 delta 差量包,校验 Sparkle 签名后**原地替换**,失败回滚;无匹配 delta 时回退完整包。
- **Windows** 支持 MSIX 和便携版、暂存更新、自定义便携版目录和安装后启动检查。普通更新沿用当前安装方式。
  - **便携版 Skydive**。如果 Codex 内的按钮提示「该进程没有程序包标识符」，请以普通权限打开 Manager，在首页点 **打开 Skydive**。入口要求便携版已由 Manager 管理，安装在本地磁盘上，且包含 Skydive 和配套 CLI。安装目录和 Codex 用户目录不能通过目录联接或符号链接重定向。按提示登录 ChatGPT、确认屏幕权限，完成设置后按 `Ctrl+Shift+Space` 输入任务。无需注册 Codex MSIX。[账号和地区要求由 OpenAI 决定](https://help.openai.com/en/articles/20001745-using-skydive-on-mac-and-windows)。
  - **使用 Codex 内的原图标（实验性）**。Manager 安装或更新带 Skydive 的 Windows 便携版时，会从已验签的官方包读取校验信息，默认开启原图标。完全退出 Codex，再以普通权限从 Manager 或它创建的桌面、开始菜单快捷方式启动。点原图标可以打开或隐藏输入框、返回草稿，点方块可以停止任务。可在设置中关闭「便携版 Skydive 图标」。旧安装若没有可验证的缓存，可用 Manager 重新安装官方包。直接运行程序或新版界面暂不兼容时，仍可用 Manager 首页的 **打开 Skydive**。
  - Manager 对照本次安装的官方包校验文件，通过本次启动专用的调试管道连接应用，在主窗口同步原按钮和提示，并通过 Windows 辅助功能接口操作同一便携目录的 Skydive。该功能不修改应用文件，不使用全局鼠标钩子，也不单独打开网络端口。皮肤功能仍沿用自己的本机调试端口。完全退出 Codex 后，辅助进程会退出，独立的 Skydive 可继续运行。关闭开关并重启 Codex 即可恢复原图标行为。此功能不会授予 MSIX 包身份或额外系统权限。
  - Manager 会校验两个可执行文件的 OpenAI 签名、初始化本地 CLI，再独立启动 Skydive。Windows 可能在启动时重建环境，Manager 会在当前用户的环境变量中临时补上缺少的 `CODEX_CLI_PATH` 和 `CODEX_HOME`，启动调用返回后核对并移除本次写入的值。已有值冲突时会停止，保留原设置。如果启动中断，下次打开 Manager 时会尝试清理残留的临时值。Manager 只尝试传递启动设置中的代理和证书变量。Windows 重建环境时可能忽略这些设置，若连接失败，请检查 Windows 用户级代理和证书。
  - 遇到 `0x80073D28` 时，请完全退出管理器，以管理员身份重新运行后重试。通过版本列表下载时可勾选「选择文件夹保留 MSIX 安装包」，之后可从本地安装包安装。

## Codex 主题皮肤(素材化 UI)

Manager 内置 [awesome-codex-skins](https://github.com/Wangnov/awesome-codex-skins)(`.codexskin` 标准、工具链与画廊)的官方运行时:

<p align="center">
  <a href="https://github.com/Wangnov/awesome-codex-skins"><img src="https://raw.githubusercontent.com/Wangnov/awesome-codex-skins/main/skins/guts-terminal/previews/home.webp" width="49%" alt="TPC GUTS 指挥终端"><img src="https://raw.githubusercontent.com/Wangnov/awesome-codex-skins/main/skins/rei-eva00/previews/home.webp" width="49%" alt="NERV 零号机 绫波丽"></a>
</p>

- **在线皮肤库**:主题页直连 [skins.agentsmirror.com](https://skins.agentsmirror.com/index.json),一键安装(下载后 sha256 校验);
- **试穿**:对运行中的 Codex 秒级热切换,不落盘、随时还原;**应用**:持久生效,含 Codex 原生 accent/字体配置;**还原**:一键回到原生外观;
- **导入**:`.codexskin` 文件选择或直接拖入主题页;
- 皮肤经 CDP 注入,**不修改任何应用文件、签名完好**;每张预览都是质量门下的真机截图。想自己做一款?生产线(Claude Code / Codex 通用的 Agent Skill)就在 [awesome-codex-skins](https://github.com/Wangnov/awesome-codex-skins)。

## 工作原理

### 检测 → 规划 → 执行

应用先在本机探测 Codex 的安装状态与平台能力,生成安装 / 更新 / 卸载计划,确认后再执行破坏性操作(更新前做版本与签名校验,规避 TOCTOU)。

### 双后端镜像 + 按地域分流

自更新与 payload 下载共用 `codexapp.agentsmirror.com` 这条短链,由 Cloudflare Worker 路由:全球从 R2 直供,中国大陆按 `CF-IPCountry` 分流到 IHEP S3 的预签名地址——同一条链接,自动选最优节点。

### 发布流水线

打 `v*` tag 触发 `release.yml`:四平台构建(瞬时下载失败自动重试)→ macOS inside-out Developer ID 签名 + 公证 + 重打 updater 包 → Windows updater 产物签名 → 发布 GitHub Release → 自动同步到 R2 + IHEP 镜像。

### 生态:codex-app-mirror

Manager 是 [codex-app-mirror](https://github.com/Wangnov/codex-app-mirror) 的下游客户端。镜像负责把官方 Codex 安装包原样、可校验、国内可达地分发,并提供 Sparkle 增量更新源;Manager 负责把这些能力变成本地的安装与更新体验。两者职责清晰、各自窄而稳。

## 技术栈与本地开发

- **前端**:React 19 · TypeScript · Vite · GSAP
- **外壳**:Tauri v2(无边框弹层窗口)
- **后端**:Rust 命令层 + 应用服务 / 端口 / 平台适配;`codex-mac-engine`(Sparkle)与 `codex-win-engine`(MSIX/便携)两个独立 crate

```bash
npm install
npm run tauri:dev      # 本地开发
npm run check          # 类型检查
npm run tauri:build    # 本地构建(未签名)
```

## 边界

- 不修改、不重打包 Codex 安装包
- 不绕过 OpenAI / Microsoft 的授权或本机安装策略
- 不伪造或重算 Sparkle 签名(只字节级复制官方签名)
- 不替代 OpenAI、Microsoft Store 的官方分发渠道

## 政策与隐私

- [镜像与分发服务使用条款](https://codexapp.agentsmirror.com/terms/)（[摘要](docs/terms-of-service.md)）：`*.agentsmirror.com` 在线带宽及中科院高能所（IHEP）科研公益存储节点的非商业使用边界、二次分发 Fork 替换默认端点要求，以及纯免费开源工具免审批接入规范。
- [代码签名政策](docs/code-signing-policy.md):签名供应商方案(SignPath Foundation 已不再推进)、项目角色、逐次人工审批、可签工件边界与生产签名启用前的验证要求。
- [隐私政策](docs/privacy.md):Manager 更新检查、下载源/代理网络行为、官网本地存储、本地诊断与第三方连接元数据。

## 致谢

- **[LINUX DO](https://linux.do/)** 社区 —— 安装体验、更新链路、问题反馈的讨论都汇聚于此。
- **中国科学院高能物理研究所(IHEP)** —— 提供国内 S3 镜像存储,让中国大陆的自更新与下载低延迟直达。

## Star History

<p align="center">
  <a href="https://star-history.com/#Wangnov/Codex-App-Manager&Date">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=Wangnov/Codex-App-Manager&type=Date&theme=dark" />
      <img alt="Star History Chart" src="https://api.star-history.com/svg?repos=Wangnov/Codex-App-Manager&type=Date" width="75%" />
    </picture>
  </a>
</p>

## 许可与服务条款

- **仓库源代码**：[MIT](./LICENSE)（若 Fork 后进行非纯公益二次分发，须按[《服务使用条款》](https://codexapp.agentsmirror.com/terms/)移除或替换默认 `*.agentsmirror.com` 镜像端点）。
- **在线镜像服务**：受[《镜像与分发服务使用条款》](https://codexapp.agentsmirror.com/terms/)约束。本项目与 OpenAI、Microsoft 无隶属或背书关系。

---

<a id="readme-en"></a>

# English

`Codex App Manager` is an **install / update / uninstall manager** for the official OpenAI Codex desktop app: it detects the locally installed Codex, plans and performs install, incremental update, and clean uninstall, and offers one-click launch. It consumes the upstream [codex-app-mirror](https://github.com/Wangnov/codex-app-mirror) (mirror + Sparkle update feed) to manage the Codex payload, and **also self-updates** through its own China-reachable mirror. The Manager does not build or modify Codex — it owns only the client-side "install & update" experience.

## At a glance

| Capability | Detail |
|---|---|
| 🧭 **One-stop management** | Detects the local Codex install, plans install / update / uninstall, launches Codex in one click |
| 🔄 **Incremental update (macOS)** | Consumes codex-app-mirror's Sparkle appcast, downloads only the **delta** between versions, verifies EdDSA signatures byte-for-byte, rolls back on failure |
| 🪟 **Windows** | MSIX / portable install and staged updates; MSIX health check after install, with a warning on stripped systems |
| 🆕 **Self-update** | The Manager updates itself via **R2 (global) + IHEP S3 (China)**, with GitHub fallback; signatures sign the bytes, so a byte-identical mirror stays valid |
| 🌏 **Reachable in China** | Self-update and payload downloads share one mirror link, auto-routed by region (IHEP in China, R2 elsewhere) — transparent to users |
| 🎨 **Warm material UI** | OKLCH palette, material depth, polished dark + light themes, GSAP-orchestrated entrances and transitions |
| 🌐 **11 languages** | Auto-selected from the system locale, including Arabic RTL |
| 🍎 **Transparent signing status** | macOS Developer ID signing + Apple notarization; the Windows installer is not Authenticode-signed yet, while self-update artifacts carry the Tauri updater signature |

## Download & install

> [!IMPORTANT]
> **Free & open-source notice**: This project is completely free and open source — there are no WeChat public-account password gates, paywalls, or third-party bundled installers. Only download from the official GitHub repository (`Wangnov/Codex-App-Manager`) or the official `codexapp.agentsmirror.com` mirror listed here, and verify downloads against `SHA256SUMS` in the Release.

### macOS — Homebrew (recommended)

```bash
brew install --cask wangnov/tap/codex-app-manager
```

### Direct download

Grab your platform's file from the [latest GitHub Release](https://github.com/Wangnov/Codex-App-Manager/releases/latest) (global), or use the **agentsmirror mirror** (no VPN needed in China; a Cloudflare Worker routes by region — IHEP for mainland China, R2 elsewhere):

| Platform | File | Mirror link |
|---|---|---|
| Apple Silicon Mac | `CodexAppManager_aarch64.dmg` | [⤓ mirror](https://codexapp.agentsmirror.com/manager/latest/CodexAppManager_aarch64.dmg) |
| Intel Mac | `CodexAppManager_x86_64.dmg` | [⤓ mirror](https://codexapp.agentsmirror.com/manager/latest/CodexAppManager_x86_64.dmg) |
| Windows x64 | `CodexAppManager_x64-setup.exe` | [⤓ mirror](https://codexapp.agentsmirror.com/manager/latest/CodexAppManager_x64-setup.exe) |
| Windows ARM64 | `CodexAppManager_arm64-setup.exe` | [⤓ mirror](https://codexapp.agentsmirror.com/manager/latest/CodexAppManager_arm64-setup.exe) |

The macOS builds are **Developer ID signed + Apple notarized**, so Gatekeeper won't block first launch. The Windows installers (`CodexAppManager_x64-setup.exe` / `CodexAppManager_arm64-setup.exe`) are **not Authenticode-signed** yet, so SmartScreen may warn on first run; the Tauri updater signature used for in-app updates verifies bytes only and is not Windows publisher trust. The SignPath Foundation application is no longer being pursued; the project is instead planning a paid cloud-HSM certificate, and current downloads must not be described as signed until one is actually configured and verified. See the [code signing policy](docs/code-signing-policy.md) and [Windows signing and verification](docs/windows-signing.md).

After downloading, compare the file with `SHA256SUMS` from the same GitHub Release. Use PowerShell on Windows or `shasum` on macOS:

```powershell
Get-FileHash .\CodexAppManager_x64-setup.exe -Algorithm SHA256
# Or ARM64:
Get-FileHash .\CodexAppManager_arm64-setup.exe -Algorithm SHA256
```

```bash
shasum -a 256 CodexAppManager_aarch64.dmg
```

The mirror links always resolve to the **latest** release — `/manager/latest/` is auto-resolved to the current version by the Cloudflare Worker, with no per-release edits; after install, the Manager also keeps **itself** up to date via in-app self-update (below).

> Once the Manager is installed, it installs and updates the actual Codex desktop app for you — you don't need to download Codex separately.

## Self-update (the Manager itself)

The Manager ships the Tauri updater and checks for new versions of itself in this order:

1. `https://codexapp.agentsmirror.com/manager/latest.json` — its own mirror: **R2 globally, auto-failover to IHEP S3 for mainland China**
2. `https://github.com/Wangnov/Codex-App-Manager/releases/latest/download/latest.json` — GitHub fallback

The signatures in `latest.json` sign the **installer bytes**, not the URL, so the mirror only re-hosts the bytes verbatim and rewrites the download URL — the signature stays valid. On every stable release, CI syncs the artifacts and a rewritten `latest.json` to both mirrors (installers under a versioned path `…/manager/<version>/…` so long caching is safe; `latest.json` at the fixed root with a short cache), so **self-update never depends on GitHub** — which matters most inside China.

## Managing & updating Codex itself

The Manager manages the Codex desktop payload through the upstream mirror:

- **macOS**: reads the mirror's Sparkle appcast (arm64 / x64), plans against the installed build, prefers the delta enclosure, verifies the Sparkle signature, then **swaps in place** with rollback on failure; falls back to the full archive when no delta matches.
- **Windows** supports MSIX and Portable, staged updates, custom Portable locations and a launch check after installation. Regular updates keep the current format.
  - **Skydive on Portable**. If the button in Codex reports a missing package identity, run Manager without administrator privileges and choose **Open Skydive** on Home. This entry requires a managed portable installation on a local drive with both Skydive and the bundled CLI. Use local paths without junctions or symlinks for the app and Codex home directories. Follow the ChatGPT sign-in and screen permission prompts, then press `Ctrl+Shift+Space` to enter a task. This opens Skydive independently without registering the Codex MSIX. [OpenAI account and region requirements apply](https://help.openai.com/en/articles/20001745-using-skydive-on-mac-and-windows).
  - **Use the original Skydive button in Codex (experimental)**. Manager enables the button by default when it installs or updates Windows Portable from a verified package that includes Skydive. Quit Codex completely, then open it as a standard user through Manager or its desktop or Start menu shortcuts. Click the button to open or hide the input, return to a draft, or stop a running task with the square icon. Turn off **Portable Skydive button** in Settings to opt out. If an older install has no verifiable cached package, reinstall the official package through Manager. When launching directly or using an incompatible UI, choose **Open Skydive** on Manager’s Home screen.
  - Manager checks the installed files against the verified official package for that installation. A private debugging pipe connects the helper to the main window for this launch. It updates the original button and tooltip and uses Windows accessibility controls in Skydive from the same installation. This feature leaves the app files intact, uses no global mouse hook and opens no network port of its own. Themes still use their existing loopback port. The helper exits when Codex quits. Standalone Skydive can keep running. Disable the switch and restart Codex to restore the original behavior. This feature does not grant MSIX package identity or additional system privileges.
  - Manager verifies the OpenAI signatures on both executables and initializes the local CLI. Windows may rebuild the environment at launch. Manager temporarily adds missing `CODEX_CLI_PATH` and `CODEX_HOME` values to the user environment for the Shell call and removes only its own unchanged values when the call returns. Conflicting settings stop the launch and are left intact. After an interrupted launch, Manager checks for leftover temporary values on its next start. Manager only forwards proxy and certificate variables from the launch settings. If Windows rebuilds the environment, it may discard them. If you cannot connect, check your user proxy and certificate settings in Windows.
  - For `0x80073D28`, fully quit Manager and run it as administrator before retrying. The version picker can save the verified MSIX to a folder for later offline installation.

## Codex skins (asset-based UI themes)

The Manager is the official runtime for [awesome-codex-skins](https://github.com/Wangnov/awesome-codex-skins) — the `.codexskin` standard, toolchain & gallery:

<p align="center">
  <a href="https://github.com/Wangnov/awesome-codex-skins"><img src="https://raw.githubusercontent.com/Wangnov/awesome-codex-skins/main/skins/guts-terminal/previews/home.webp" width="49%" alt="TPC GUTS Command Terminal"><img src="https://raw.githubusercontent.com/Wangnov/awesome-codex-skins/main/skins/rei-eva00/previews/home.webp" width="49%" alt="NERV EVA-00 Rei"></a>
</p>

- **Online skin library**: the theme page pulls [skins.agentsmirror.com](https://skins.agentsmirror.com/index.json) for one-click installs (sha256-verified downloads);
- **Try-on**: live hot-swap on a running Codex, nothing persisted, instantly revertible; **Apply**: persistent, incl. native accent/font config; **Restore**: one click back to stock;
- **Import**: pick or drag a `.codexskin` straight onto the theme page;
- Skins inject over CDP — **no app file is modified, the signature stays intact**; every preview is a real screenshot taken under an automated quality gate. Want to make your own? The production line (an agent skill for both Claude Code and Codex) lives in [awesome-codex-skins](https://github.com/Wangnov/awesome-codex-skins).

## How it works

### Detect → plan → execute

The app first probes the local Codex install state and platform capabilities, produces an install / update / uninstall plan, and only then performs destructive operations (with a version + signature check before the swap to guard against TOCTOU).

### Two-tier mirror + geo routing

Self-update and payload downloads share the `codexapp.agentsmirror.com` link, fronted by a Cloudflare Worker: global traffic is served straight from R2, mainland-China traffic is routed by `CF-IPCountry` to a presigned IHEP S3 URL — one link, auto-routed to the fastest node.

### Release pipeline

Pushing a `v*` tag triggers `release.yml`: four-platform build (with automatic retry on transient download hiccups) → macOS inside-out Developer ID signing + notarization + updater repackage → Windows updater artifact signing → publish the GitHub Release → auto-sync to the R2 + IHEP mirror.

### Ecosystem: codex-app-mirror

The Manager is the downstream client of [codex-app-mirror](https://github.com/Wangnov/codex-app-mirror). The mirror distributes the official Codex installers verbatim, verifiably, and reachably inside China, and serves the Sparkle incremental-update feed; the Manager turns those into a local install-and-update experience. Both stay narrow and stable, with clear responsibilities.

## Tech stack & local development

- **Frontend**: React 19 · TypeScript · Vite · GSAP
- **Shell**: Tauri v2 (frameless popover window)
- **Backend**: Rust command layer with app services / ports / platform adapters; two standalone crates `codex-mac-engine` (Sparkle) and `codex-win-engine` (MSIX/portable)

```bash
npm install
npm run tauri:dev      # local development
npm run check          # type-check
npm run tauri:build    # local (unsigned) build
```

## Non-goals

- Does not modify or repackage Codex installers
- Does not bypass OpenAI / Microsoft authorization or local install policies
- Does not forge or recompute Sparkle signatures (official signatures are copied verbatim)
- Is not a replacement for official OpenAI / Microsoft Store distribution

## Policy and privacy

- [Code signing policy](docs/code-signing-policy.md): signing provider plan (SignPath Foundation is no longer being pursued), project roles, per-request human approval, artifact scope, and the verification required before production signing can go live.
- [Privacy policy](docs/privacy.md): Manager update checks, download-source and proxy behavior, website local storage, local diagnostics, and third-party connection metadata.

## Acknowledgements

- **[LINUX DO](https://linux.do/)** community — the home for feedback on install experience, update links, and bug reports.
- **Institute of High Energy Physics, Chinese Academy of Sciences (IHEP)** — provides the S3 mirror storage that keeps self-update and downloads fast and reachable inside mainland China.

## Star History

<p align="center">
  <a href="https://star-history.com/#Wangnov/Codex-App-Manager&Date">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=Wangnov/Codex-App-Manager&type=Date&theme=dark" />
      <img alt="Star History Chart" src="https://api.star-history.com/svg?repos=Wangnov/Codex-App-Manager&type=Date" width="75%" />
    </picture>
  </a>
</p>

## License & Terms of Service

- **Repository source code**: [MIT](./LICENSE) (forks redistributed outside purely non-commercial open-source use must replace default `*.agentsmirror.com` endpoints per the [Terms of Service](https://codexapp.agentsmirror.com/terms/)).
- **Hosted mirror service**: governed by the [Mirror & Distribution Service Terms](https://codexapp.agentsmirror.com/terms/). Not affiliated with or endorsed by OpenAI or Microsoft.
