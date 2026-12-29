# Risuko

<p>
  <a href="https://risuko.app">
    <img src="./static/logo.svg" width="256" alt="Risuko App Icon" />
  </a>
</p>

## A full-featured download manager

![GitHub_Release](https://img.shields.io/github/v/release/yuemiyuki/risuko?include_prereleases&style=for-the-badge&link=https%3A%2F%2Fgithub.com%2FYueMiyuki%2FRisuko%2Freleases)
![Rust](https://img.shields.io/badge/Rust-black?style=for-the-badge&logo=rust&logoColor=#E57324)
![GPUI](https://img.shields.io/badge/GPUI-Native%20Desktop-1f6feb?style=for-the-badge)
![Android](https://img.shields.io/badge/Android-Material%203-3DDC84?style=for-the-badge&logo=android&logoColor=white)

English | [简体中文](./README-CN.md)

Risuko is a full-featured download manager that supports downloading HTTP, FTP, BitTorrent, Magnet, etc.

Risuko has a clean and easy to use interface. I hope you will like it 👻.

✈️ [Official Website](https://risuko.app)

## 💽 Installation

### Github release
Download from [GitHub Releases](https://github.com/YueMiyuki/Risuko/releases) and install it. On Debian, Ubuntu and Fedora, install from the APT / DNF repos below instead.

From v1.3.0 on, every download on the release page comes with a `.sha256` file. Earlier releases have one only for the Windows installers and portable builds and the Linux AppImages. To check a download, put both files in the same folder and run:
```
# Linux
shasum -a 256 -c Risuko_<version>_linux_x64.AppImage.sha256

# macOS, Apple silicon (for an Intel Mac, replace arm64 with x64)
shasum -a 256 -c Risuko_<version>_darwin_arm64.dmg.sha256

# Windows (PowerShell): compare this with the hash in the .sha256 file
Get-FileHash .\Risuko_<version>_win32_x64.setup.exe -Algorithm SHA256
```

### NPM Package
Risuko provide a npm package together with the engine
```
pnpm install -g @risuko/app
risuko-app
```

Or Install CLI only
```
pnpm install -g @risuko/cli
risuko --help
```


### Homebrew
Risuko is also available on Homebrew, you can install it with the following command:
```bash
# CLI
brew install yuemiyuki/risuko/risuko-cli

# Desktop app (Cask)
brew install --cask yuemiyuki/risuko/risuko-app
```

### WinGet (Windows)
```powershell
# Desktop app
winget install -e --id YueMiyuki.Risuko

# CLI
winget install -e --id YueMiyuki.Risuko.CLI
```

### APT (Debian / Ubuntu)
```bash
sudo curl -fsSLo /usr/share/keyrings/risuko.gpg https://dl.risuko.app/apt/risuko.gpg
echo "deb [signed-by=/usr/share/keyrings/risuko.gpg] https://dl.risuko.app/apt stable main" | sudo tee /etc/apt/sources.list.d/risuko.list
sudo apt update

# Desktop app
sudo apt install risuko

# CLI (installed as risuko-cli)
sudo apt install risuko-cli
```

### DNF (Fedora / RHEL)
```bash
sudo curl -fsSLo /etc/yum.repos.d/risuko.repo https://dl.risuko.app/rpm/risuko.repo

# Desktop app
sudo dnf install risuko

# CLI (installed as risuko-cli)
sudo dnf install risuko-cli
```

### AUR (Arch Linux)
Available on the AUR as [`risuko-bin`](https://aur.archlinux.org/packages/risuko-bin) and [`risuko-cli-bin`](https://aur.archlinux.org/packages/risuko-cli-bin), installable with any AUR helper (such as `yay` or `paru`):
```bash
# Desktop app
yay -S risuko-bin

# CLI (installed as risuko-cli)
yay -S risuko-cli-bin
```


## 🖥 User Interface

![risuko-screenshot-task-en.png](./static/readme/UI.png)

## ⌨️ Development

### Clone Code

```bash
git clone https://github.com/YueMiyuki/Risuko
```

### Install Dependencies

Requires Node.js >= 22.18, pnpm, and Rust 1.95 or newer (CI and release builds use `nightly-2026-10-22`).

```bash
cd Risuko
pnpm install
```

### Dev Mode

```bash
pnpm run dev
```

### Build Release

```bash
pnpm run build
```

On macOS the app is signed ad-hoc unless `APPLE_SIGNING_IDENTITY` names a Developer ID Application identity. With it, `APPLE_NOTARY_PROFILE` (a `notarytool store-credentials` profile) or `APPLE_API_KEY_PATH`, `APPLE_API_KEY_ID` and `APPLE_API_ISSUER` also notarize and staple the app and DMG. See `scripts/macos-sign.mjs`.

### Android

Requires Android SDK 36, build-tools 36.0.0, NDK 27.2.12479018, JDK 17+, and Rust Android targets.

```bash
# Unit tests
pnpm android:test

# Debug build, single ABI (arm64)
pnpm android:build:debug

# Release APKs (split per ABI), then sign
pnpm android:build:signed

# Standalone CLI binaries for all Android ABIs
pnpm android:cli
```

The standalone Material 3 Jetpack Compose project lives under `android/` and compiles `crates/risuko-mobile` into `librisuko_mobile.so` automatically via Gradle (`CargoAndroidBuildTask`) with 16 KB ELF page alignment.

Signing reads `ANDROID_SIGNING_KEYSTORE_PATH` (or `ANDROID_SIGNING_KEYSTORE_BASE64` in CI), `ANDROID_SIGNING_KEYSTORE_PASSWORD`, `ANDROID_SIGNING_KEY_ALIAS`, and optionally `ANDROID_SIGNING_KEY_PASSWORD`. See `scripts/sign-android-apks.mjs`.

## 🛠 Technology Stack

- Unified Rust Engine & Core (`risuko-engine`, `risuko-bt`, `risuko-ed2k`, `risuko-slsk`, `risuko-http`, `risuko-share`, `risuko-core`)
- Native GPU-accelerated Desktop UI via [GPUI (`gpui-kit`)](https://crates.io/crates/gpui-kit)
- Native Material 3 Android UI via Kotlin + Jetpack Compose + CameraX + JNI (`risuko-mobile`)

## ☑️ TODO

See pinned issues for roadmap

## 🤝 Contribute [![PRs Welcome](https://img.shields.io/badge/PRs-welcome-brightgreen.svg?style=flat)](http://makeapullrequest.com)

If you are interested in participating in joint development, PR and Forks are welcome!

## Optimizations

Risuko is a much smaller download than the original, and uses less memory and CPU while idle  
All measurements were captured while idle using the command `psrecord <PID> --plot memory.png --include-children --duration 60`  
Application info provided by Finder  
Compared to the original, Risuko v2.2.0 (measured on Apple Silicon in December 2026, with the window visible and the start-up work finished, median of three runs) has:
  - ~91% less bundle size (219.3 MB -> 20.2 MB)
  - ~74% less memory usage (~425MB -> 111.3MB flat). With native GPUI rendering, macOS no longer spawns external WebKit helper processes, so `psrecord` captures the entire application footprint
  - ~99% less peak CPU usage (~145% -> 0.7% peak, 0.007% average while idle)

| Risuko v0.3.0 | Risuko v2.2.0 |
| ----------- | ----------- |
| ![0.3.0_mem](./static/readme/v0.3.0_Memory.png) | ![2.2.0_mem](./static/readme/v2.2.0_Memory.png) |
| ![0.3.0_appinfo](./static/readme/v0.3.0_AppInfo.png) | ![2.2.0_appinfo](./static/readme/v2.2.0_AppInfo.png) |

This is generated with [psrecord](https://github.com/astrofrog/psrecord)

## 🌍 Internationalization

Translations into versions for other languages are welcome 🧐! Please read the [translation guide](./docs/CONTRIBUTING.md#-translation-guide) before starting translations.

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

## 📜 License

[MIT](https://opensource.org/licenses/MIT) Copyright (c) 2018-present Dr_rOot, Copyright (c) 2026-present YueMiyuki

Original project from [agalwood](https://github.com/agalwood/Motrix)
