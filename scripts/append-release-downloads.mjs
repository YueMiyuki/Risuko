#!/usr/bin/env node
import { readdirSync, readFileSync, writeFileSync } from "node:fs";
import { pathToFileURL } from "node:url";

export const START_MARKER = "<!-- risuko-downloads:start -->";
export const END_MARKER = "<!-- risuko-downloads:end -->";

function assetUrl(repo, tag, file) {
	return `https://github.com/${repo}/releases/download/${encodeURIComponent(tag)}/${encodeURIComponent(file)}`;
}

function link(label, repo, tag, file) {
	return `[${label}](${assetUrl(repo, tag, file)})`;
}

function findAsset(assets, pattern) {
	return assets.find((name) => pattern.test(name)) ?? "";
}

const WINGET_APP = "`winget install -e --id YueMiyuki.Risuko`";
const LINUX_NOTES =
	"Also via [APT / DNF](https://risuko.app/download), [Flathub](https://flathub.org/en/apps/app.risuko.Risuko) & [AUR](https://aur.archlinux.org/packages/risuko-bin)";

export function renderDownloadSection({ repo, tag, assets }) {
	const list = [...assets].sort();
	const appRows = [];

	const macArm = findAsset(list, /^Risuko_.+_darwin_arm64\.dmg$/);
	if (macArm) {
		appRows.push([
			"**macOS**",
			"Apple Silicon (arm64)",
			link("DMG", repo, tag, macArm),
			"Recommended · `brew install --cask yuemiyuki/risuko/risuko-app`",
		]);
	}
	const macX64 = findAsset(list, /^Risuko_.+_darwin_x64\.dmg$/);
	if (macX64) {
		appRows.push([
			"**macOS**",
			"Intel (x64)",
			link("DMG", repo, tag, macX64),
			"`brew install --cask yuemiyuki/risuko/risuko-app`",
		]);
	}

	const winX64Setup = findAsset(list, /^Risuko_.+_win32_x64\.setup\.exe$/);
	const winX64Portable = findAsset(
		list,
		/^Risuko_.+_win32_x64\.portable\.exe$/,
	);
	if (winX64Setup || winX64Portable) {
		const links = [
			winX64Setup ? link("Installer", repo, tag, winX64Setup) : "",
			winX64Portable ? link("Portable", repo, tag, winX64Portable) : "",
		].filter(Boolean);
		appRows.push([
			"**Windows**",
			"64-bit (x64)",
			links.join(" · "),
			`Recommended · ${WINGET_APP}`,
		]);
	}

	const winIa32Setup = findAsset(list, /^Risuko_.+_win32_ia32\.setup\.exe$/);
	const winIa32Portable = findAsset(
		list,
		/^Risuko_.+_win32_ia32\.portable\.exe$/,
	);
	if (winIa32Setup || winIa32Portable) {
		const links = [
			winIa32Setup ? link("Installer", repo, tag, winIa32Setup) : "",
			winIa32Portable ? link("Portable", repo, tag, winIa32Portable) : "",
		].filter(Boolean);
		appRows.push([
			"**Windows**",
			"32-bit (x86)",
			links.join(" · "),
			`Legacy 32-bit Windows · ${WINGET_APP}`,
		]);
	}

	const linuxX64 = findAsset(list, /^Risuko_.+_linux_x64\.AppImage$/);
	if (linuxX64) {
		appRows.push([
			"**Linux**",
			"x64 (x86_64)",
			link("AppImage", repo, tag, linuxX64),
			LINUX_NOTES,
		]);
	}
	const linuxArm64 = findAsset(list, /^Risuko_.+_linux_arm64\.AppImage$/);
	if (linuxArm64) {
		appRows.push([
			"**Linux**",
			"ARM64 (aarch64)",
			link("AppImage", repo, tag, linuxArm64),
			LINUX_NOTES,
		]);
	}

	const androidArm64 = findAsset(list, /^Risuko_.+_android_arm64\.apk$/);
	if (androidArm64) {
		appRows.push([
			"**Android**",
			"ARM64 (arm64-v8a)",
			link("APK", repo, tag, androidArm64),
			"Recommended for modern Android devices",
		]);
	}
	const androidArm = findAsset(list, /^Risuko_.+_android_arm\.apk$/);
	if (androidArm) {
		appRows.push([
			"**Android**",
			"ARM 32-bit (armeabi-v7a)",
			link("APK", repo, tag, androidArm),
			"Older 32-bit Android devices",
		]);
	}
	const androidX64 = findAsset(list, /^Risuko_.+_android_x64\.apk$/);
	if (androidX64) {
		appRows.push([
			"**Android**",
			"x86_64",
			link("APK", repo, tag, androidX64),
			"64-bit emulators / Chromebooks",
		]);
	}
	const androidX86 = findAsset(list, /^Risuko_.+_android_x86\.apk$/);
	if (androidX86) {
		appRows.push([
			"**Android**",
			"x86",
			link("APK", repo, tag, androidX86),
			"32-bit emulators",
		]);
	}

	const cliSpecs = [
		[
			"**macOS**",
			"Apple Silicon (arm64)",
			/^risuko-cli-darwin-arm64\.tar\.gz$/,
		],
		["**macOS**", "Intel (x64)", /^risuko-cli-darwin-x64\.tar\.gz$/],
		["**Windows**", "64-bit (x64)", /^risuko-cli-win32-x64\.zip$/],
		["**Linux**", "x64 (x86_64)", /^risuko-cli-linux-x64\.tar\.gz$/],
		["**Linux**", "ARM64 (aarch64)", /^risuko-cli-linux-arm64\.tar\.gz$/],
		["**Android**", "ARM64 (arm64-v8a)", /^risuko-cli-android-arm64\.tar\.gz$/],
		[
			"**Android**",
			"ARM 32-bit (armeabi-v7a)",
			/^risuko-cli-android-arm\.tar\.gz$/,
		],
		["**Android**", "x86_64", /^risuko-cli-android-x64\.tar\.gz$/],
		["**Android**", "x86", /^risuko-cli-android-x86\.tar\.gz$/],
	];
	const cliRows = [];
	for (const [osLabel, archLabel, pattern] of cliSpecs) {
		const file = findAsset(list, pattern);
		if (file) {
			cliRows.push([osLabel, archLabel, link(file, repo, tag, file)]);
		}
	}

	if (appRows.length === 0 && cliRows.length === 0) {
		return "";
	}

	const lines = [START_MARKER, "## Downloads", ""];
	if (appRows.length > 0) {
		lines.push(
			"| Platform | Architecture | Download | Notes |",
			"| --- | --- | --- | --- |",
			...appRows.map((cols) => `| ${cols.join(" | ")} |`),
			"",
		);
	}
	if (cliRows.length > 0) {
		lines.push(
			"<details>",
			"<summary>Standalone CLI (<code>risuko-cli</code>)</summary>",
			"",
			"| Platform | Architecture | Archive |",
			"| --- | --- | --- |",
			...cliRows.map((cols) => `| ${cols.join(" | ")} |`),
			"",
			"Or install via `brew install yuemiyuki/risuko/risuko-cli` / `winget install -e --id YueMiyuki.Risuko.CLI` / `yay -S risuko-cli-bin` / `npx @risuko/cli`.",
			"",
			"</details>",
			"",
		);
	}
	lines.push(
		"> Need help choosing or want CDN mirror links? Visit [risuko.app/download](https://risuko.app/download). Every download includes a matching `.sha256` checksum in the assets below.",
		END_MARKER,
	);
	return lines.join("\n");
}

export function upsertDownloadSection(body, section) {
	const normalized = String(body ?? "")
		.replace(/\r\n/g, "\n")
		.trimEnd();
	if (!section) {
		return normalized;
	}
	const startIdx = normalized.indexOf(START_MARKER);
	const endIdx = normalized.indexOf(END_MARKER);
	if (startIdx !== -1 && endIdx !== -1 && endIdx > startIdx) {
		const before = normalized.slice(0, startIdx).trimEnd();
		const after = normalized.slice(endIdx + END_MARKER.length).trimStart();
		return [before, section, after].filter(Boolean).join("\n\n");
	}
	return normalized ? `${normalized}\n\n${section}` : section;
}

if (
	process.argv[1] &&
	import.meta.url === pathToFileURL(process.argv[1]).href
) {
	const [assetsDir, bodyInPath, bodyOutPath] = process.argv.slice(2);
	const repo = process.env.REPO?.trim();
	const tag = process.env.TAG?.trim();
	if (!assetsDir || !bodyInPath || !bodyOutPath || !repo || !tag) {
		console.error(
			"Usage: REPO=owner/repo TAG=vX.Y.Z node scripts/append-release-downloads.mjs <assets-dir> <body-in> <body-out>",
		);
		process.exit(2);
	}
	const assets = readdirSync(assetsDir);
	const existing = readFileSync(bodyInPath, "utf8");
	const section = renderDownloadSection({ repo, tag, assets });
	const updated = upsertDownloadSection(existing, section);
	writeFileSync(bodyOutPath, `${updated}\n`);
}
