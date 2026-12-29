import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { buildDownloadManifest } from "./build-download-manifest.mjs";

test("the download manifest lists published files without their sidecars", () => {
	const dir = mkdtempSync(join(tmpdir(), "dl-manifest-"));
	try {
		for (const name of [
			"a.exe",
			"a.exe.sha256",
			"a.exe.sig",
			"b.dmg",
			"latest.json",
			"manifest.json",
		]) {
			writeFileSync(join(dir, name), "data");
		}
		mkdirSync(join(dir, "nested"));

		const manifest = buildDownloadManifest(dir, { tag: "v1.2.3-beta.1" });

		assert.equal(manifest.version, "1.2.3-beta.1");
		assert.equal(manifest.name, "v1.2.3-beta.1");
		assert.deepEqual(
			manifest.assets.map((asset) => asset.name),
			["a.exe", "b.dmg"],
		);
		assert.equal(manifest.assets[0].size, 4);
		assert.equal(
			manifest.assets[0].sha256,
			createHash("sha256").update("data").digest("hex"),
		);
		assert.throws(
			() => buildDownloadManifest(dir, { tag: "1.2.3" }),
			/tag must look like/,
		);
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});
