import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import {
	mkdirSync,
	mkdtempSync,
	readdirSync,
	readFileSync,
	rmSync,
	writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import test from "node:test";

import { packageReleaseAssets } from "./package-release-assets.mjs";

function write(path, contents) {
	mkdirSync(dirname(path), { recursive: true });
	writeFileSync(path, contents);
}

async function withBuild(target, files, callback) {
	const root = mkdtempSync(join(tmpdir(), "risuko-release-assets-"));
	try {
		write(
			join(root, "crates", "Cargo.toml"),
			'[workspace.package]\nversion = "1.2.3"\n',
		);
		write(join(root, "LICENSE"), "MIT");
		const profileDir = join(root, "crates", "target", target, "release");
		for (const file of files) {
			write(join(profileDir, file), file);
		}
		await callback(
			(options) => packageReleaseAssets({ root, target, ...options }),
			root,
		);
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
}

test("release assets get their published names and checksums", async () => {
	const cases = [
		[
			"aarch64-apple-darwin",
			["bundle/macos/Risuko.app.tar.gz", "bundle/dmg/Risuko.dmg"],
			["darwin_arm64.app.tar.gz", "darwin_arm64.dmg"],
		],
		[
			"x86_64-unknown-linux-gnu",
			["bundle/appimage/a.AppImage", "bundle/deb/a.deb", "bundle/rpm/a.rpm"],
			["linux_x64.AppImage"],
		],
		[
			"i686-pc-windows-msvc",
			["bundle/nsis/Risuko_1.2.3_ia32-setup.exe", "Risuko.exe"],
			["win32_ia32.setup.exe", "win32_ia32.portable.exe"],
		],
	];
	for (const [target, files, endings] of cases) {
		await withBuild(target, files, async (pack, root) => {
			const names = await pack({ kind: "desktop", isRelease: true });
			assert.deepEqual(
				names,
				endings.map((ending) => `Risuko_1.2.3_${ending}`),
			);
			const out = join(root, "dist", "release");
			const digest = createHash("sha256")
				.update(readFileSync(join(out, names[0])))
				.digest("hex");
			assert.equal(
				readFileSync(join(out, `${names[0]}.sha256`), "utf8"),
				`${digest}  ${names[0]}\n`,
			);
			assert.equal(readdirSync(out).length, names.length * 2);
			if (target.includes("linux")) {
				assert.deepEqual(readdirSync(join(root, "dist", "linux-packages")), [
					"Risuko_1.2.3_linux_x64.deb",
					"Risuko_1.2.3_linux_x64.rpm",
				]);
			}
		});
	}
});

test("a preview build packages no DMG and a missing bundle fails", async () => {
	await withBuild(
		"x86_64-apple-darwin",
		["bundle/macos/Risuko.app.tar.gz"],
		async (pack) => {
			assert.deepEqual(await pack({ kind: "desktop" }), [
				"Risuko_1.2.3_darwin_x64.app.tar.gz",
			]);
			await assert.rejects(
				pack({ kind: "desktop", isRelease: true }),
				/Expected exactly one \*\.dmg/,
			);
		},
	);
});

test("Android APKs and the CLI archive keep their names", async () => {
	await withBuild("x86_64-linux-android", ["risuko"], async (pack, root) => {
		write(
			join(
				root,
				"android/app/build/outputs/apk/x86_64/release/app-x86_64-release.apk",
			),
			"apk",
		);
		assert.deepEqual(await pack({ kind: "apk", isPreview: true }), [
			"Risuko_1.2.3_android_x64-preview.apk",
		]);
		if (process.platform !== "win32") {
			assert.deepEqual(await pack({ kind: "cli" }), [
				"risuko-cli-android-x64.tar.gz",
			]);
		}
	});
});
