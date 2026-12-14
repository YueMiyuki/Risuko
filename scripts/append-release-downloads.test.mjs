import assert from "node:assert/strict";
import test from "node:test";
import {
	END_MARKER,
	renderDownloadSection,
	START_MARKER,
	upsertDownloadSection,
} from "./append-release-downloads.mjs";

const SAMPLE_ASSETS = [
	"Risuko_2.0.0_darwin_arm64.dmg",
	"Risuko_2.0.0_darwin_arm64.app.tar.gz",
	"Risuko_2.0.0_darwin_arm64.app.tar.gz.sig",
	"Risuko_2.0.0_darwin_x64.dmg",
	"Risuko_2.0.0_win32_x64.setup.exe",
	"Risuko_2.0.0_win32_x64.portable.exe",
	"Risuko_2.0.0_win32_ia32.setup.exe",
	"Risuko_2.0.0_win32_ia32.portable.exe",
	"Risuko_2.0.0_linux_x64.AppImage",
	"Risuko_2.0.0_linux_arm64.AppImage",
	"Risuko_2.0.0_android_arm64.apk",
	"Risuko_2.0.0_android_arm.apk",
	"Risuko_2.0.0_android_x64.apk",
	"Risuko_2.0.0_android_x86.apk",
	"risuko-cli-android-arm.tar.gz",
	"risuko-cli-android-arm64.tar.gz",
	"risuko-cli-android-x64.tar.gz",
	"risuko-cli-android-x86.tar.gz",
	"risuko-cli-darwin-arm64.tar.gz",
	"risuko-cli-darwin-x64.tar.gz",
	"risuko-cli-linux-arm64.tar.gz",
	"risuko-cli-linux-x64.tar.gz",
	"risuko-cli-win32-x64.zip",
	"latest.json",
];

test("renderDownloadSection builds desktop, android, and CLI tables without updater internals", () => {
	const md = renderDownloadSection({
		repo: "YueMiyuki/Risuko",
		tag: "v2.0.0",
		assets: SAMPLE_ASSETS,
	});
	assert.ok(md.startsWith(START_MARKER));
	assert.ok(md.endsWith(END_MARKER));
	assert.match(
		md,
		/\[DMG\]\(https:\/\/github\.com\/YueMiyuki\/Risuko\/releases\/download\/v2\.0\.0\/Risuko_2\.0\.0_darwin_arm64\.dmg\)/,
	);
	assert.match(
		md,
		/\[Installer\]\(https:\/\/github\.com\/YueMiyuki\/Risuko\/releases\/download\/v2\.0\.0\/Risuko_2\.0\.0_win32_x64\.setup\.exe\) · \[Portable\]\(https:\/\/github\.com\/YueMiyuki\/Risuko\/releases\/download\/v2\.0\.0\/Risuko_2\.0\.0_win32_x64\.portable\.exe\)/,
	);
	assert.match(md, /Risuko_2\.0\.0_linux_x64\.AppImage/);
	assert.match(
		md,
		/\[Flathub\]\(https:\/\/flathub\.org\/en\/apps\/app\.risuko\.Risuko\)/,
	);
	assert.match(md, /Risuko_2\.0\.0_android_arm64\.apk/);
	assert.match(md, /risuko-cli-darwin-arm64\.tar\.gz/);
	assert.match(md, /risuko-cli-android-arm64\.tar\.gz/);
	assert.match(md, /risuko-cli-android-arm\.tar\.gz/);
	assert.match(md, /risuko-cli-android-x64\.tar\.gz/);
	assert.match(md, /risuko-cli-android-x86\.tar\.gz/);
	assert.match(md, /Recommended · `winget install -e --id YueMiyuki\.Risuko`/);
	assert.match(
		md,
		/Legacy 32-bit Windows · `winget install -e --id YueMiyuki\.Risuko`/,
	);
	assert.match(md, /`winget install -e --id YueMiyuki\.Risuko\.CLI`/);
	assert.match(
		md,
		/\[AUR\]\(https:\/\/aur\.archlinux\.org\/packages\/risuko-bin\)/,
	);
	assert.match(md, /`yay -S risuko-cli-bin`/);
	assert.doesNotMatch(md, /app\.tar\.gz/);
	assert.doesNotMatch(md, /latest\.json/);
});

test("renderDownloadSection omits missing platforms and returns empty when no assets match", () => {
	const partial = renderDownloadSection({
		repo: "YueMiyuki/Risuko",
		tag: "v2.0.0",
		assets: ["Risuko_2.0.0_darwin_arm64.dmg"],
	});
	assert.match(partial, /Apple Silicon/);
	assert.doesNotMatch(partial, /Windows/);
	assert.doesNotMatch(partial, /winget/);
	assert.doesNotMatch(partial, /AUR/);
	assert.doesNotMatch(partial, /Standalone CLI/);
	assert.equal(
		renderDownloadSection({
			repo: "YueMiyuki/Risuko",
			tag: "v2.0.0",
			assets: ["latest.json"],
		}),
		"",
	);
});

test("upsertDownloadSection appends once and replaces existing marked block idempotently", () => {
	const section1 = renderDownloadSection({
		repo: "YueMiyuki/Risuko",
		tag: "v2.0.0",
		assets: ["Risuko_2.0.0_darwin_arm64.dmg"],
	});
	const section2 = renderDownloadSection({
		repo: "YueMiyuki/Risuko",
		tag: "v2.0.0",
		assets: SAMPLE_ASSETS,
	});
	const base = "Intro\r\n\r\n## What's Changed\r\n* item";
	const first = upsertDownloadSection(base, section1);
	assert.ok(first.startsWith("Intro\n\n## What's Changed\n* item\n\n"));
	assert.equal(first.split(START_MARKER).length, 2);

	const second = upsertDownloadSection(first, section2);
	assert.equal(second.split(START_MARKER).length, 2);
	assert.match(second, /Risuko_2\.0\.0_win32_x64\.setup\.exe/);
	assert.ok(second.startsWith("Intro\n\n## What's Changed\n* item\n\n"));
	assert.equal(upsertDownloadSection(second, section2), second);
});
