#!/usr/bin/env node
import { readFileSync, writeFileSync } from "node:fs";
import { pathToFileURL } from "node:url";

export const START_MARKER = "<!-- risuko-downloads-start -->";
export const END_MARKER = "<!-- risuko-downloads-end -->";

const PLATFORM_ORDER = new Map([
	["darwin", 0],
	["win32", 1],
	["linux", 2],
	["android", 3],
]);

const PLATFORM_NAMES = new Map([
	["darwin", "macOS"],
	["win32", "Windows"],
	["linux", "Linux"],
	["android", "Android"],
]);

const ARCH_ORDER = new Map([
	["darwin/arm64", 0],
	["darwin/x64", 1],
	["darwin/universal", 2],
	["win32/x64", 0],
	["win32/arm64", 1],
	["win32/ia32", 2],
	["win32/x86", 3],
	["linux/x64", 0],
	["linux/arm64", 1],
	["android/arm64", 0],
	["android/arm", 1],
	["android/x64", 2],
	["android/x86", 3],
	["android/universal", 4],
]);

const TARGET_LABELS = new Map([
	["darwin/arm64", "Apple Silicon (`arm64`)"],
	["darwin/x64", "Intel (`x64`)"],
	["darwin/universal", "Universal"],
	["win32/x64", "64-bit (`x64`, most PCs)"],
	["win32/arm64", "ARM64 (`arm64`)"],
	["win32/ia32", "32-bit (`x86`, older PCs)"],
	["win32/x86", "32-bit (`x86`, older PCs)"],
	["linux/x64", "x64 (`x86_64`)"],
	["linux/arm64", "ARM64 (`aarch64`)"],
	["android/arm64", "ARM64 (`arm64-v8a`, most devices)"],
	["android/arm", "ARM32 (`armeabi-v7a`, older devices)"],
	["android/x64", "x64 (`x86_64`, emulators)"],
	["android/x86", "x86 (32-bit emulators)"],
	["android/universal", "Universal"],
]);

const EXT_ORDER = new Map([
	["dmg", 0],
	["setup.exe", 0],
	["msi", 1],
	["portable.exe", 2],
	["AppImage", 0],
	["deb", 1],
	["rpm", 2],
	["tar.gz", 3],
	["app.tar.gz", 4],
	["AppImage.tar.gz", 4],
	["apk", 0],
]);

const ALWAYS_LABELED_EXTS = new Map([
	["setup.exe", "Installer"],
	["portable.exe", "Portable"],
	["msi", "MSI"],
	["deb", "Debian/Ubuntu"],
	["rpm", "Fedora/RHEL"],
]);

const MULTI_LABELED_EXTS = new Map([
	["dmg", "DMG"],
	["AppImage", "AppImage"],
	["tar.gz", "Archive"],
	["app.tar.gz", "Archive"],
	["AppImage.tar.gz", "Archive"],
	["apk", "APK"],
]);

const UPDATER_NOTE_ORDER = [".app.tar.gz", ".AppImage.tar.gz", "latest.json"];

function normalizeOs(os) {
	const lower = os.toLowerCase();
	if (lower === "macos") {
		return "darwin";
	}
	if (lower === "windows") {
		return "win32";
	}
	return lower;
}

function normalizeArch(arch) {
	const lower = arch.toLowerCase();
	if (lower === "aarch64" || lower === "arm64-v8a") {
		return "arm64";
	}
	if (lower === "armv7" || lower === "armeabi-v7a") {
		return "arm";
	}
	if (lower === "x86_64") {
		return "x64";
	}
	if (lower === "i686") {
		return "x86";
	}
	return lower;
}

function buildFallbackUrl(repo, tag, name) {
	if (!repo || !tag) {
		return "";
	}
	return `https://github.com/${repo}/releases/download/${encodeURIComponent(tag)}/${encodeURIComponent(name)}`;
}

function normalizeAsset(raw, { repo, tag }) {
	if (typeof raw === "string") {
		return { name: raw, url: buildFallbackUrl(repo, tag, raw) };
	}
	if (!raw || typeof raw.name !== "string" || !raw.name) {
		return null;
	}
	if (raw.state && raw.state !== "uploaded") {
		return null;
	}
	const url =
		raw.url ||
		raw.browser_download_url ||
		buildFallbackUrl(repo, tag, raw.name);
	return { name: raw.name, url };
}

function parseAssetName(name) {
	const appMatch = name.match(/^Risuko_[^_]+_([a-z0-9]+)_([a-z0-9_]+)\.(.+)$/i);
	if (appMatch) {
		return {
			kind: "app",
			os: normalizeOs(appMatch[1]),
			arch: normalizeArch(appMatch[2]),
			ext: appMatch[3],
		};
	}
	const cliMatch = name.match(/^risuko-cli-([a-z0-9]+)-([a-z0-9_-]+)\.(.+)$/i);
	if (cliMatch) {
		return {
			kind: "cli",
			os: normalizeOs(cliMatch[1]),
			arch: normalizeArch(cliMatch[2]),
			ext: cliMatch[3],
		};
	}
	return null;
}

function formatLink(asset) {
	const label = `\`${asset.name.replace(/\|/g, "\\|")}\``;
	if (!asset.url) {
		return label;
	}
	const safeUrl = asset.url.replace(/\)/g, "%29");
	return `[${label}](${safeUrl})`;
}

function formatAppCell(apps) {
	if (apps.length === 0) {
		return "—";
	}
	const multiple = apps.length > 1;
	return apps
		.map((asset) => {
			const prefix =
				ALWAYS_LABELED_EXTS.get(asset.ext) ??
				(multiple ? MULTI_LABELED_EXTS.get(asset.ext) : undefined);
			const link = formatLink(asset);
			return prefix ? `${prefix}: ${link}` : link;
		})
		.join("<br>");
}

function formatCliCell(clis) {
	if (clis.length === 0) {
		return "—";
	}
	return clis.map((asset) => formatLink(asset)).join("<br>");
}

function formatCodeList(items) {
	const wrapped = items.map((item) => `\`${item}\``);
	if (wrapped.length === 1) {
		return wrapped[0];
	}
	if (wrapped.length === 2) {
		return `${wrapped[0]} and ${wrapped[1]}`;
	}
	return `${wrapped.slice(0, -1).join(", ")}, and ${wrapped[wrapped.length - 1]}`;
}

export function buildDownloadTable(assets, options = {}) {
	if (!Array.isArray(assets)) {
		throw new Error("assets must be an array");
	}

	const groups = new Map();
	const updaterArtifacts = new Set();
	let hasSha256 = false;
	let hasSig = false;

	for (const raw of assets) {
		const asset = normalizeAsset(raw, options);
		if (!asset) {
			continue;
		}
		if (asset.name.endsWith(".sha256")) {
			hasSha256 = true;
			continue;
		}
		if (asset.name.endsWith(".sig")) {
			hasSig = true;
			continue;
		}
		if (asset.name === "latest.json") {
			updaterArtifacts.add("latest.json");
			continue;
		}
		if (asset.name === "manifest.json") {
			continue;
		}

		const parsed = parseAssetName(asset.name);
		if (!parsed) {
			continue;
		}
		const key = `${parsed.os}/${parsed.arch}`;
		let row = groups.get(key);
		if (!row) {
			row = { os: parsed.os, arch: parsed.arch, key, apps: [], clis: [] };
			groups.set(key, row);
		}
		const entry = { name: asset.name, url: asset.url, ext: parsed.ext };
		if (parsed.kind === "app") {
			row.apps.push(entry);
		} else {
			row.clis.push(entry);
		}
	}

	const rows = [];
	for (const row of groups.values()) {
		if (row.os === "darwin" && row.apps.some((a) => a.ext === "dmg")) {
			const before = row.apps.length;
			row.apps = row.apps.filter((a) => a.ext !== "app.tar.gz");
			if (row.apps.length < before) {
				updaterArtifacts.add(".app.tar.gz");
			}
		}
		if (row.os === "linux" && row.apps.some((a) => a.ext === "AppImage")) {
			const before = row.apps.length;
			row.apps = row.apps.filter((a) => a.ext !== "AppImage.tar.gz");
			if (row.apps.length < before) {
				updaterArtifacts.add(".AppImage.tar.gz");
			}
		}
		if (row.apps.length === 0 && row.clis.length === 0) {
			continue;
		}
		row.apps.sort(
			(a, b) =>
				(EXT_ORDER.get(a.ext) ?? 99) - (EXT_ORDER.get(b.ext) ?? 99) ||
				a.name.localeCompare(b.name),
		);
		row.clis.sort((a, b) => a.name.localeCompare(b.name));
		rows.push(row);
	}

	if (rows.length === 0) {
		throw new Error("no downloadable release assets found");
	}

	rows.sort(
		(a, b) =>
			(PLATFORM_ORDER.get(a.os) ?? 99) - (PLATFORM_ORDER.get(b.os) ?? 99) ||
			a.os.localeCompare(b.os) ||
			(ARCH_ORDER.get(a.key) ?? 99) - (ARCH_ORDER.get(b.key) ?? 99) ||
			a.arch.localeCompare(b.arch),
	);

	const hasCli = rows.some((row) => row.clis.length > 0);
	const lines = [
		"## Downloads",
		"",
		hasCli
			? "| Platform | Target | App | CLI |"
			: "| Platform | Target | Download |",
		hasCli ? "| --- | --- | --- | --- |" : "| --- | --- | --- |",
	];

	for (const row of rows) {
		const platform = PLATFORM_NAMES.get(row.os) ?? row.os;
		const target = TARGET_LABELS.get(row.key) ?? `\`${row.arch}\``;
		const appCell = formatAppCell(row.apps);
		if (hasCli) {
			lines.push(
				`| **${platform}** | ${target} | ${appCell} | ${formatCliCell(row.clis)} |`,
			);
		} else {
			lines.push(`| **${platform}** | ${target} | ${appCell} |`);
		}
	}

	const notes = [];
	const orderedUpdater = UPDATER_NOTE_ORDER.filter((item) =>
		updaterArtifacts.has(item),
	);
	if (orderedUpdater.length > 0) {
		const verb = orderedUpdater.length === 1 ? "is" : "are";
		notes.push(
			`${formatCodeList(orderedUpdater)} ${verb} for the built-in auto-updater.`,
		);
	}
	if (hasSha256 && hasSig) {
		notes.push(
			"Matching `.sha256` checksums and `.sig` signatures are in the release assets below.",
		);
	} else if (hasSha256) {
		notes.push(
			"Matching `.sha256` checksums are in the release assets below.",
		);
	} else if (hasSig) {
		notes.push("Matching `.sig` signatures are in the release assets below.");
	}
	if (notes.length > 0) {
		lines.push("", `> ${notes.join(" ")}`);
	}

	return lines.join("\n");
}

export function appendDownloadTable(body, table) {
	const existing = String(body ?? "");
	const block = `${START_MARKER}\n${table.trim()}\n${END_MARKER}`;
	const startIdx = existing.indexOf(START_MARKER);
	if (startIdx !== -1) {
		const endIdx = existing.indexOf(END_MARKER, startIdx + START_MARKER.length);
		if (endIdx !== -1) {
			return `${existing.slice(0, startIdx)}${block}${existing.slice(endIdx + END_MARKER.length)}`;
		}
	}
	if (existing.trim() === "") {
		return `${block}\n`;
	}
	return `${existing.trimEnd()}\n\n${block}\n`;
}

export function updateReleaseBody(release, options = {}) {
	if (!release || typeof release !== "object") {
		throw new Error("release object required");
	}
	const table = buildDownloadTable(release.assets, options);
	return appendDownloadTable(release.body, table);
}

if (
	process.argv[1] &&
	import.meta.url === pathToFileURL(process.argv[1]).href
) {
	const [inputPath, outputPath] = process.argv.slice(2);
	if (!inputPath) {
		console.error(
			"Usage: build-release-download-table.mjs <release-json> [out-md]",
		);
		process.exit(2);
	}
	const release = JSON.parse(readFileSync(inputPath, "utf8"));
	const updated = updateReleaseBody(release, {
		repo: process.env.REPO,
		tag: process.env.TAG || release.tagName || release.tag_name,
	});
	if (outputPath) {
		writeFileSync(outputPath, updated);
		console.log(`wrote ${outputPath}`);
	} else {
		process.stdout.write(updated);
	}
}
