import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, relative } from "node:path";
import test from "node:test";
import { cleanPaths } from "./clean.mjs";

test("debug builds survive unless a full clean is asked for", () => {
	const root = mkdtempSync(join(tmpdir(), "risuko-clean-"));
	try {
		for (const dir of [
			"debug/incremental",
			"release",
			"aarch64-apple-darwin/debug",
			"aarch64-apple-darwin/release",
			"x86_64-pc-windows-msvc/debug",
			"aarch64-linux-android/debug",
		]) {
			mkdirSync(join(root, "crates", "target", dir), { recursive: true });
		}
		const removed = (...flags) =>
			cleanPaths(new Set(flags), root, join(root, "crates", "target")).map(
				(path) => relative(root, path).replaceAll("\\", "/"),
			);

		assert.deepEqual(removed().sort(), [
			"crates/target/aarch64-apple-darwin/release",
			"crates/target/release",
			"crates/target/x86_64-pc-windows-msvc",
		]);
		assert.ok(
			removed("--android").includes("crates/target/aarch64-linux-android"),
		);
		assert.ok(
			removed("--incremental").includes("crates/target/debug/incremental"),
		);
		assert.deepEqual(removed("--full"), ["crates/target"]);
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});
