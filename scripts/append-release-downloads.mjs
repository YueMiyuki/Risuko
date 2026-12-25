#!/usr/bin/env node
import { readdirSync, readFileSync, writeFileSync } from "node:fs";
import { isMain } from "./lib/run.mjs";

export const START_MARKER = "<!-- risuko-downloads:start -->";
export const END_MARKER = "<!-- risuko-downloads:end -->";

function assetUrl(repo, tag, file) {
	return `https://github.com/${repo}/releases/download/${encodeURIComponent(tag)}/${encodeURIComponent(file)}`;
}

function link(label, repo, tag, file) {
	return `[${label}](${assetUrl(repo, tag, file)})`;
}

const WINGET_APP = "`winget install -e --id YueMiyuki.Risuko`";
const LINUX_NOTES =
	"Also via [APT / DNF](https://risuko.app/download), [Flathub](https://flathub.org/en/apps/app.risuko.Risuko) & [AUR](https://aur.archlinux.org/packages/risuko-bin)";
const BREW = "`brew install --cask yuemiyuki/risuko/risuko-app`";
const WINDOWS_FILES = [
	["Installer", "setup.exe"],
	["Portable", "portable.exe"],
];

const desktop = (os, arch, extension, label = extension) => [
	[label, `${os}_${arch}.${extension}`],
];
const windows = (arch) =>
	WINDOWS_FILES.map(([label, extension]) => [
		label,
		`win32_${arch}.${extension}`,
	]);

const APP_ROWS = [
	[
		"**macOS**",
		"Apple Silicon (arm64)",
		desktop("darwin", "arm64", "dmg", "DMG"),
		`Recommended · ${BREW}`,
	],
	["**macOS**", "Intel (x64)", desktop("darwin", "x64", "dmg", "DMG"), BREW],
	[
		"**Windows**",
		"64-bit (x64)",
		windows("x64"),
		`Recommended · ${WINGET_APP}`,
	],
	[
		"**Windows**",
		"32-bit (x86)",
		windows("ia32"),
		`Legacy 32-bit Windows · ${WINGET_APP}`,
	],
	[
		"**Linux**",
		"x64 (x86_64)",
		desktop("linux", "x64", "AppImage"),
		LINUX_NOTES,
	],
	[
		"**Linux**",
		"ARM64 (aarch64)",
		desktop("linux", "arm64", "AppImage"),
		LINUX_NOTES,
	],
	[
		"**Android**",
		"ARM64 (arm64-v8a)",
		desktop("android", "arm64", "apk", "APK"),
		"Recommended for modern Android devices",
	],
	[
		"**Android**",
		"ARM 32-bit (armeabi-v7a)",
		desktop("android", "arm", "apk", "APK"),
		"Older 32-bit Android devices",
	],
	[
		"**Android**",
		"x86_64",
		desktop("android", "x64", "apk", "APK"),
		"64-bit emulators / Chromebooks",
	],
	[
		"**Android**",
		"x86",
		desktop("android", "x86", "apk", "APK"),
		"32-bit emulators",
	],
];

const CLI_ROWS = [
	["**macOS**", "Apple Silicon (arm64)", "darwin-arm64.tar.gz"],
	["**macOS**", "Intel (x64)", "darwin-x64.tar.gz"],
	["**Windows**", "64-bit (x64)", "win32-x64.zip"],
	["**Linux**", "x64 (x86_64)", "linux-x64.tar.gz"],
	["**Linux**", "ARM64 (aarch64)", "linux-arm64.tar.gz"],
	["**Android**", "ARM64 (arm64-v8a)", "android-arm64.tar.gz"],
	["**Android**", "ARM 32-bit (armeabi-v7a)", "android-arm.tar.gz"],
	["**Android**", "x86_64", "android-x64.tar.gz"],
	["**Android**", "x86", "android-x86.tar.gz"],
];

function table(columns, rows) {
	return [
		`| ${columns.join(" | ")} |`,
		`| ${columns.map(() => "---").join(" | ")} |`,
		...rows.map((cells) => `| ${cells.join(" | ")} |`),
		"",
	];
}

export function renderDownloadSection({ repo, tag, assets }) {
	const appRows = APP_ROWS.flatMap(([os, arch, files, notes]) => {
		const links = files.flatMap(([label, ending]) => {
			const file = assets.find(
				(name) => name.startsWith("Risuko_") && name.endsWith(`_${ending}`),
			);
			return file ? [link(label, repo, tag, file)] : [];
		});
		return links.length ? [[os, arch, links.join(" · "), notes]] : [];
	});
	const cliRows = CLI_ROWS.flatMap(([os, arch, ending]) => {
		const file = `risuko-cli-${ending}`;
		return assets.includes(file)
			? [[os, arch, link(file, repo, tag, file)]]
			: [];
	});
	if (appRows.length === 0 && cliRows.length === 0) {
		return "";
	}

	const lines = [START_MARKER, "## Downloads", ""];
	if (appRows.length > 0) {
		lines.push(
			...table(["Platform", "Architecture", "Download", "Notes"], appRows),
		);
	}
	if (cliRows.length > 0) {
		lines.push(
			"<details>",
			"<summary>Standalone CLI (<code>risuko-cli</code>)</summary>",
			"",
			...table(["Platform", "Architecture", "Archive"], cliRows),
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

if (isMain(import.meta)) {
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
