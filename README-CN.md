# Risuko

<p>
  <a href="https://risuko.app">
    <img src="./static/logo.svg" width="256" alt="Risuko App Icon" />
  </a>
</p>

## 一款全能的下载工具

![GitHub_Release](https://img.shields.io/github/v/release/yuemiyuki/risuko?include_prereleases&style=for-the-badge&link=https%3A%2F%2Fgithub.com%2FYueMiyuki%2FRisuko%2Freleases)
![Rust](https://img.shields.io/badge/Rust-black?style=for-the-badge&logo=rust&logoColor=#E57324)
![GPUI](https://img.shields.io/badge/GPUI-Native%20Desktop-1f6feb?style=for-the-badge)
![Android](https://img.shields.io/badge/Android-Material%203-3DDC84?style=for-the-badge&logo=android&logoColor=white)

[English](./README.md) | 简体中文

Risuko 是一款全能的下载工具，支持下载 HTTP、FTP、BT、磁力链等资源。它的界面简洁易用，希望大家喜欢 👻。

✈️ 去 [官网](https://risuko.app) 逛逛

## 💽 安装

### Github 下载
从 [GitHub Releases](https://github.com/YueMiyuki/Risuko/releases) 下载并安装。Debian、Ubuntu 和 Fedora 请使用下方的 APT / DNF 软件源

从 v1.3.0 起，发布页上的每个下载文件都附带一个 `.sha256` 文件；更早的版本只有 Windows 安装包、便携版和 Linux AppImage 附带。校验下载时，把两个文件放在同一目录下运行：
```
# Linux
shasum -a 256 -c Risuko_<版本>_linux_x64.AppImage.sha256

# macOS，Apple 芯片（Intel 机型把 arm64 换成 x64）
shasum -a 256 -c Risuko_<版本>_darwin_arm64.dmg.sha256

# Windows (PowerShell)：将输出与 .sha256 文件中的哈希值对比
Get-FileHash .\Risuko_<版本>_win32_x64.setup.exe -Algorithm SHA256
```

### NPM 包
Risuko 提供 NPM 包，包含 UI 和 Risuko 引擎
```
pnpm install -g @risuko/app
risuko-app
```

或只安装CLI
```
pnpm install -g @risuko/cli
risuko --help
```

### Homebrew
Risuko 也可以通过 Homebrew 安装，使用以下命令：
```bash
# CLI
brew install yuemiyuki/risuko/risuko-cli

# 桌面应用 (Cask)
brew install --cask yuemiyuki/risuko/risuko-app
```

### WinGet (Windows)
```powershell
# 桌面应用
winget install -e --id YueMiyuki.Risuko

# CLI
winget install -e --id YueMiyuki.Risuko.CLI
```

### APT (Debian / Ubuntu)
```bash
sudo curl -fsSLo /usr/share/keyrings/risuko.gpg https://dl.risuko.app/apt/risuko.gpg
echo "deb [signed-by=/usr/share/keyrings/risuko.gpg] https://dl.risuko.app/apt stable main" | sudo tee /etc/apt/sources.list.d/risuko.list
sudo apt update

# 桌面应用
sudo apt install risuko

# CLI（命令为 risuko-cli）
sudo apt install risuko-cli
```

### DNF (Fedora / RHEL)
```bash
sudo curl -fsSLo /etc/yum.repos.d/risuko.repo https://dl.risuko.app/rpm/risuko.repo

# 桌面应用
sudo dnf install risuko

# CLI（命令为 risuko-cli）
sudo dnf install risuko-cli
```

### AUR (Arch Linux)
已上架 AUR（[`risuko-bin`](https://aur.archlinux.org/packages/risuko-bin) 与 [`risuko-cli-bin`](https://aur.archlinux.org/packages/risuko-cli-bin)），可使用任意 AUR 助手（如 `yay` 或 `paru`）安装：
```bash
# 桌面应用
yay -S risuko-bin

# CLI（命令为 risuko-cli）
yay -S risuko-cli-bin
```

## 🖥 应用界面

![risuko-screenshot-task-cn.png](./static/readme/UI.png)

## ⌨️ 本地开发

### 克隆代码

```bash
git clone https://github.com/YueMiyuki/Risuko
```

### 安装依赖

需要 Node.js >= 22.18、pnpm，以及 Rust 1.95 或更新版本（CI 和发布构建使用 `nightly-2026-10-22`）。

```bash
cd Risuko
pnpm install
```

天朝大陆用户建议使用淘宝的 npm 源

```bash
npm config set registry 'https://registry.npmmirror.com'
```

### 开发模式

```bash
pnpm run dev
```

### 编译打包

```bash
pnpm run build
```

macOS 上默认使用 ad-hoc 签名；设置 `APPLE_SIGNING_IDENTITY` 为 Developer ID Application 身份后改用该证书签名，再配上 `APPLE_NOTARY_PROFILE`（`notarytool store-credentials` 保存的配置）或 `APPLE_API_KEY_PATH`、`APPLE_API_KEY_ID`、`APPLE_API_ISSUER`，还会对应用和 DMG 进行公证并装订票据。详见 `scripts/macos-sign.mjs`。

### Android

需要 Android SDK 36、build-tools 36.0.0、NDK 27.2.12479018、JDK 17+，以及 Rust 的 Android 目标

```bash
# 单元测试
pnpm android:test

# Debug 包，单 ABI（arm64）
pnpm android:build:debug

# Release 拆 ABI 打包，并签名
pnpm android:build:signed

# 编译全 ABI 的 Android 独立 CLI 二进制
pnpm android:cli
```

独立的 Material 3 Jetpack Compose 项目位于 `android/`，会通过 Gradle（`CargoAndroidBuildTask`）自动将 `crates/risuko-mobile` 编译为 `librisuko_mobile.so`（16 KB ELF 页对齐）。

签名相关的环境变量在 `scripts/sign-android-apks.mjs`：`ANDROID_SIGNING_KEYSTORE_PATH`（CI 用 `ANDROID_SIGNING_KEYSTORE_BASE64`）、`ANDROID_SIGNING_KEYSTORE_PASSWORD`、`ANDROID_SIGNING_KEY_ALIAS`，可选 `ANDROID_SIGNING_KEY_PASSWORD`。

## 🛠 技术栈

- 统一 Rust 引擎与核心（`risuko-engine`、`risuko-bt`、`risuko-ed2k`、`risuko-slsk`、`risuko-http`、`risuko-share`、`risuko-core`）
- 原生 GPU 加速桌面端界面：[GPUI (`gpui-kit`)](https://crates.io/crates/gpui-kit)
- 原生 Material 3 Android 客户端：Kotlin + Jetpack Compose + CameraX + JNI（`risuko-mobile`）

## ☑️ TODO

请看Issue的roadmap


## 性能

Risuko 的安装包比原始版本小得多，空闲时占用的内存和 CPU 也更少  
所有数据都是在空闲状态下使用命令 `psrecord <PID> --plot memory.png --include-children --duration 60` 捕获  
应用信息由 Finder 提供  
相比原始版本，Risuko v2.2.0（2026 年 12 月在 Apple Silicon 上测得，窗口保持可见且启动阶段的工作已完成，取三次测量的中位数）具有：
  - ~91% 的包体积减少（219.3 MB -> 20.2 MB）
  - ~74% 的内存使用量减少（~425MB -> 稳定 111.3MB）。改用原生 GPUI 渲染后，macOS 不再为窗口启动外部 WebKit 进程，因此 `psrecord` 统计的即为应用完整内存占用
  - ~99% 的峰值 CPU 使用率降低（~145% -> 峰值 0.7%，空闲平均 0.007%）

| Risuko v0.3.0 | Risuko v2.2.0 |
| ----------- | ----------- |
| ![0.3.0_mem](./static/readme/v0.3.0_Memory.png) | ![2.2.0_mem](./static/readme/v2.2.0_Memory.png) |
| ![0.3.0_appinfo](./static/readme/v0.3.0_AppInfo.png) | ![2.2.0_appinfo](./static/readme/v2.2.0_AppInfo.png) |

本数据通过 [psrecord](https://github.com/astrofrog/psrecord) 生成

## 🤝 参与共建 [![PRs Welcome](https://img.shields.io/badge/PRs-welcome-brightgreen.svg?style=flat)](http://makeapullrequest.com)

如果你有兴趣参与共同开发，欢迎 FORK 和 PR。

## 🌍 国际化

欢迎大家将 Risuko 翻译成更多的语言版本 🧐，开工之前请先阅读一下 [翻译指南](./docs/CONTRIBUTING-CN.md#-翻译指南)。

| Key   | Name                | Status                                                                                                      |
| ----- | :------------------ | :---------------------------------------------------------------------------------------------------------- |
| ar    | Arabic              | ✔️ [@hadialqattan](https://github.com/hadialqattan), [@AhmedElTabarani](https://github.com/AhmedElTabarani) |
| bg    | Българският език    | ✔️ [@null-none](https://github.com/null-none)                                                               |
| ca    | Català              | ✔️ [@marcizhu](https://github.com/marcizhu)                                                                 |
| de    | Deutsch             | ✔️ [@Schloemicher](https://github.com/Schloemicher)                                                         |
| el    | Ελληνικά            | ✔️ [@Likecinema](https://github.com/Likecinema)                                                             |
| en-US | English             | ✔️                                                                                                          |
| es    | Español             | ✔️ [@Chofito](https://github.com/Chofito)                                                                   |
| fa    | فارسی               | ✔️ [@Nima-Ra](https://github.com/Nima-Ra)                                                                   |
| fr    | Français            | ✔️ [@gpatarin](https://github.com/gpatarin)                                                                 |
| hu    | Hungarian           | ✔️ [@zalnaRs](https://github.com/zalnaRs)                                                                   |
| id    | Indonesia           | ✔️ [@aarestu](https://github.com/aarestu)                                                                   |
| it    | Italiano            | ✔️ [@blackcat-917](https://github.com/blackcat-917)                                                         |
| ja    | 日本語              | ✔️ [@hbkrkzk](https://github.com/hbkrkzk)                                                                   |
| ko    | 한국어              | ✔️ [@KOZ39](https://github.com/KOZ39)                                                                       |
| nb    | Norsk Bokmål        | ✔️ [@rubjo](https://github.com/rubjo)                                                                       |
| nl    | Nederlands          | ✔️ [@nickbouwhuis](https://github.com/nickbouwhuis)                                                         |
| pl    | Polski              | ✔️ [@KanarekLife](https://github.com/KanarekLife)                                                           |
| pt-BR | Portuguese (Brazil) | ✔️ [@andrenoberto](https://github.com/andrenoberto)                                                         |
| ro    | Română              | ✔️ [@alyn3d](https://github.com/alyn3d)                                                                     |
| ru    | Русский             | ✔️ [@bladeaweb](https://github.com/bladeaweb)                                                               |
| th    | แบบไทย              | ✔️ [@nxanywhere](https://github.com/nxanywhere)                                                             |
| tr    | Türkçe              | ✔️ [@abdullah](https://github.com/abdullah)                                                                 |
| uk    | Українська          | ✔️ [@bladeaweb](https://github.com/bladeaweb)                                                               |
| vi    | Tiếng Việt          | ✔️ [@duythanhvn](https://github.com/duythanhvn)                                                             |
| zh-CN | 简体中文            | ✔️                                                                                                          |
| zh-TW | 繁體中文            | ✔️ [@Yukaii](https://github.com/Yukaii) [@5idereal](https://github.com/5idereal)                            |

## 📜 开源许可

基于 [MIT license](https://opensource.org/licenses/MIT) 许可进行开源。Copyright (c) 2018-present Dr_rOot, Copyright (c) 2026-present YueMiyuki

原项目来自[agalwood](https://github.com/agalwood/Motrix)
