import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

import {
	appendDownloadTable,
	buildDownloadTable,
	END_MARKER,
	START_MARKER,
	updateReleaseBody,
} from "./build-release-download-table.mjs";

const SCRIPT_PATH = join(
	dirname(fileURLToPath(import.meta.url)),
	"build-release-download-table.mjs",
);

function asset(name, tag = "v1.3.0") {
	return {
		name,
		state: "uploaded",
		url: `https://github.com/YueMiyuki/Risuko/releases/download/${tag}/${name}`,
	};
}

test("builds an ordered multi-platform download table with CLI and footnotes", () => {
	const assets = [
		asset("latest.json"),
		asset("Risuko_1.3.0_android_x86.apk"),
		asset("Risuko_1.3.0_android_x86.apk.sha256"),
		asset("Risuko_1.3.0_android_x64.apk"),
		asset("Risuko_1.3.0_android_arm.apk"),
		asset("Risuko_1.3.0_android_arm64.apk"),
		asset("Risuko_1.3.0_linux_arm64.AppImage"),
		asset("Risuko_1.3.0_linux_x64.AppImage"),
		asset("Risuko_1.3.0_win32_ia32.portable.exe"),
		asset("Risuko_1.3.0_win32_ia32.setup.exe"),
		asset("Risuko_1.3.0_win32_x64.portable.exe"),
		asset("Risuko_1.3.0_win32_x64.portable.exe.sig"),
		asset("Risuko_1.3.0_win32_x64.setup.exe"),
		asset("Risuko_1.3.0_darwin_x64.dmg"),
		asset("Risuko_1.3.0_darwin_x64.app.tar.gz"),
		asset("Risuko_1.3.0_darwin_arm64.app.tar.gz"),
		asset("Risuko_1.3.0_darwin_arm64.dmg"),
		asset("risuko-cli-win32-x64.zip"),
		asset("risuko-cli-linux-arm64.tar.gz"),
		asset("risuko-cli-linux-x64.tar.gz"),
		asset("risuko-cli-darwin-x64.tar.gz"),
		asset("risuko-cli-darwin-arm64.tar.gz"),
		asset("risuko-cli-android-arm64.tar.gz"),
		asset("risuko-cli-android-arm.tar.gz"),
		asset("risuko-cli-android-x64.tar.gz"),
		asset("risuko-cli-android-x86.tar.gz"),
	];

	const table = buildDownloadTable(assets);
	const lines = table.split("\n");

	assert.equal(lines[0], "## Downloads");
	assert.equal(lines[2], "| Platform | Target | App | CLI |");

	const dataRows = lines.slice(4, 14);
	assert.equal(dataRows.length, 10);
	assert.match(
		dataRows[0],
		/^\| \*\*macOS\*\* \| Apple Silicon \(`arm64`\) \| \[`Risuko_1\.3\.0_darwin_arm64\.dmg`\]/,
	);
	assert.match(dataRows[0], /\[`risuko-cli-darwin-arm64\.tar\.gz`\]/);
	assert.doesNotMatch(dataRows[0], /app\.tar\.gz/);

	assert.match(dataRows[1], /^\| \*\*macOS\*\* \| Intel \(`x64`\)/);
	assert.match(
		dataRows[2],
		/^\| \*\*Windows\*\* \| 64-bit \(`x64`, most PCs\) \| Installer: \[`Risuko_1\.3\.0_win32_x64\.setup\.exe`\]\([^)]+\)<br>Portable: \[`Risuko_1\.3\.0_win32_x64\.portable\.exe`\]\([^)]+\) \| \[`risuko-cli-win32-x64\.zip`\]/,
	);
	assert.match(
		dataRows[3],
		/^\| \*\*Windows\*\* \| 32-bit \(`x86`, older PCs\) \| Installer: .*<br>Portable: .* \| — \|$/,
	);
	assert.match(
		dataRows[4],
		/^\| \*\*Linux\*\* \| x64 \(`x86_64`\) \| \[`Risuko_1\.3\.0_linux_x64\.AppImage`\]/,
	);
	assert.match(dataRows[5], /^\| \*\*Linux\*\* \| ARM64 \(`aarch64`\)/);
	assert.match(
		dataRows[6],
		/^\| \*\*Android\*\* \| ARM64 \(`arm64-v8a`, most devices\) \| \[`Risuko_1\.3\.0_android_arm64\.apk`\]\([^)]+\) \| \[`risuko-cli-android-arm64\.tar\.gz`\]\([^)]+\) \|$/,
	);
	assert.match(
		dataRows[7],
		/^\| \*\*Android\*\* \| ARM32 \(`armeabi-v7a`, older devices\) \| \[`Risuko_1\.3\.0_android_arm\.apk`\]\([^)]+\) \| \[`risuko-cli-android-arm\.tar\.gz`\]\([^)]+\) \|$/,
	);
	assert.match(
		dataRows[8],
		/^\| \*\*Android\*\* \| x64 \(`x86_64`, emulators\) \| \[`Risuko_1\.3\.0_android_x64\.apk`\]\([^)]+\) \| \[`risuko-cli-android-x64\.tar\.gz`\]\([^)]+\) \|$/,
	);
	assert.match(
		dataRows[9],
		/^\| \*\*Android\*\* \| x86 \(32-bit emulators\) \| \[`Risuko_1\.3\.0_android_x86\.apk`\]\([^)]+\) \| \[`risuko-cli-android-x86\.tar\.gz`\]\([^)]+\) \|$/,
	);

	assert.equal(
		lines.at(-1),
		"> `.app.tar.gz` and `latest.json` are for the built-in auto-updater. Matching `.sha256` checksums and `.sig` signatures are in the release assets below.",
	);
});

test("supports Linux tarballs, multi-format Linux bundles, and AppImage updater deduplication", () => {
	const table = buildDownloadTable([
		asset("Risuko_1.4.0_linux_x64.tar.gz", "v1.4.0"),
		asset("Risuko_1.4.0_linux_arm64.AppImage", "v1.4.0"),
		asset("Risuko_1.4.0_linux_arm64.AppImage.tar.gz", "v1.4.0"),
		asset("Risuko_1.4.0_linux_arm64.deb", "v1.4.0"),
		asset("Risuko_1.4.0_linux_arm64.rpm", "v1.4.0"),
	]);

	assert.match(table, /\| Platform \| Target \| Download \|/);
	assert.match(
		table,
		/\| \*\*Linux\*\* \| x64 \(`x86_64`\) \| \[`Risuko_1\.4\.0_linux_x64\.tar\.gz`\]\([^)]+\) \|/,
	);
	assert.match(
		table,
		/\| \*\*Linux\*\* \| ARM64 \(`aarch64`\) \| AppImage: \[`Risuko_1\.4\.0_linux_arm64\.AppImage`\]\([^)]+\)<br>Debian\/Ubuntu: \[`Risuko_1\.4\.0_linux_arm64\.deb`\]\([^)]+\)<br>Fedora\/RHEL: \[`Risuko_1\.4\.0_linux_arm64\.rpm`\]\([^)]+\) \|/,
	);
	assert.doesNotMatch(table, /Risuko_1\.4\.0_linux_arm64\.AppImage\.tar\.gz/);
	assert.match(table, /> `\.AppImage\.tar\.gz` is for the built-in auto-updater\./);
});

test("normalizes Android CLI architecture aliases into matching Android rows", () => {
	const table = buildDownloadTable([
		asset("Risuko_1.4.0_android_arm64.apk", "v1.4.0"),
		asset("risuko-cli-android-arm64-v8a.tar.gz", "v1.4.0"),
		asset("Risuko_1.4.0_android_arm.apk", "v1.4.0"),
		asset("risuko-cli-android-armeabi-v7a.tar.gz", "v1.4.0"),
		asset("risuko-cli-android-i686.tar.gz", "v1.4.0"),
	]);

	assert.match(
		table,
		/\| \*\*Android\*\* \| ARM64 \(`arm64-v8a`, most devices\) \| \[`Risuko_1\.4\.0_android_arm64\.apk`\]\([^)]+\) \| \[`risuko-cli-android-arm64-v8a\.tar\.gz`\]\([^)]+\) \|/,
	);
	assert.match(
		table,
		/\| \*\*Android\*\* \| ARM32 \(`armeabi-v7a`, older devices\) \| \[`Risuko_1\.4\.0_android_arm\.apk`\]\([^)]+\) \| \[`risuko-cli-android-armeabi-v7a\.tar\.gz`\]\([^)]+\) \|/,
	);
	assert.match(
		table,
		/\| \*\*Android\*\* \| x86 \(32-bit emulators\) \| — \| \[`risuko-cli-android-i686\.tar\.gz`\]\([^)]+\) \|/,
	);
});

test("keeps macOS app tarball when no DMG exists and skips non-uploaded assets", () => {
	const table = buildDownloadTable(
		[
			{
				name: "Risuko_1.4.0_darwin_arm64.app.tar.gz",
				browser_download_url: "https://example.com/mac.app.tar.gz",
			},
			{
				name: "Risuko_1.4.0_darwin_arm64.dmg",
				state: "starter",
				url: "https://example.com/incomplete.dmg",
			},
			"Risuko_1.4.0_android_arm64.apk",
			{ name: "manifest.json", url: "https://example.com/manifest.json" },
			{ name: "notes.txt", url: "https://example.com/notes.txt" },
		],
		{ repo: "YueMiyuki/Risuko", tag: "v1.4.0" },
	);

	assert.match(
		table,
		/\[`Risuko_1\.4\.0_darwin_arm64\.app\.tar\.gz`\]\(https:\/\/example\.com\/mac\.app\.tar\.gz\)/,
	);
	assert.match(
		table,
		/\[`Risuko_1\.4\.0_android_arm64\.apk`\]\(https:\/\/github\.com\/YueMiyuki\/Risuko\/releases\/download\/v1\.4\.0\/Risuko_1\.4\.0_android_arm64\.apk\)/,
	);
	assert.doesNotMatch(table, /incomplete\.dmg|manifest\.json|notes\.txt/);
	assert.doesNotMatch(table, /\n> /);
});

test("appends to original release notes and replaces idempotently on re-run", () => {
	const original = "## What's Changed\r\n* feat: something\r\n";
	const tableV1 = buildDownloadTable([asset("Risuko_1.3.0_darwin_arm64.dmg")]);
	const first = appendDownloadTable(original, tableV1);

	assert.equal(
		first,
		`## What's Changed\r\n* feat: something\n\n${START_MARKER}\n${tableV1}\n${END_MARKER}\n`,
	);
	assert.equal(appendDownloadTable(first, tableV1), first);

	const withTrailer = `${first}\nExtra note added by maintainer.\n`;
	const tableV2 = buildDownloadTable([
		asset("Risuko_1.3.0_darwin_arm64.dmg"),
		asset("Risuko_1.3.0_win32_x64.setup.exe"),
	]);
	const updated = appendDownloadTable(withTrailer, tableV2);
	assert.match(updated, /^## What's Changed\r\n\* feat: something\n\n<!-- risuko-downloads-start -->/);
	assert.match(updated, /Risuko_1\.3\.0_win32_x64\.setup\.exe/);
	assert.match(updated, /<!-- risuko-downloads-end -->\n\nExtra note added by maintainer\.\n$/);
	assert.equal(updated.split(START_MARKER).length, 2);
});

test("handles an empty release body without leading blank lines", () => {
	const table = buildDownloadTable([asset("Risuko_1.3.0_darwin_arm64.dmg")]);
	const body = appendDownloadTable("", table);
	assert.equal(body, `${START_MARKER}\n${table}\n${END_MARKER}\n`);
});

test("rejects invalid input and empty downloadable asset lists", () => {
	assert.throws(() => buildDownloadTable(null), /assets must be an array/);
	assert.throws(
		() => buildDownloadTable([asset("latest.json"), asset("foo.sha256")]),
		/no downloadable release assets found/,
	);
	assert.throws(() => updateReleaseBody(null), /release object required/);
});

test("CLI reads release JSON and writes updated Markdown", () => {
	const dir = mkdtempSync(join(tmpdir(), "risuko-release-table-"));
	try {
		const input = join(dir, "release.json");
		const output = join(dir, "body.md");
		writeFileSync(
			input,
			JSON.stringify({
				tagName: "v1.4.0",
				body: "Release highlights",
				assets: [
					asset("Risuko_1.4.0_darwin_arm64.dmg", "v1.4.0"),
					asset("Risuko_1.4.0_darwin_arm64.dmg.sha256", "v1.4.0"),
				],
			}),
		);

		const res = spawnSync(process.execPath, [SCRIPT_PATH, input, output], {
			encoding: "utf8",
		});
		assert.equal(res.status, 0, res.stderr);

		const written = readFileSync(output, "utf8");
		assert.match(written, /^Release highlights\n\n<!-- risuko-downloads-start -->/);
		assert.match(written, /Risuko_1\.4\.0_darwin_arm64\.dmg/);
		assert.match(written, /Matching `\.sha256` checksums are in the release assets below\./);
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});
