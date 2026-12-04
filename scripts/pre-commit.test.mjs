import assert from "node:assert/strict";
import { test } from "node:test";
import { needsKeyCheck, splitStaged } from "./pre-commit.mjs";

test("fully staged files are re-staged and partly staged ones are left alone", () => {
	assert.deepEqual(
		splitStaged(["a.mjs", "b.mjs", "c.mjs"], ["b.mjs", "unrelated.mjs"]),
		{
			restage: ["a.mjs", "c.mjs"],
			skipped: ["b.mjs"],
		},
	);
	assert.deepEqual(splitStaged([], ["b.mjs"]), { restage: [], skipped: [] });
});

test("the key check runs when a commit touches a file it reads", () => {
	assert.equal(needsKeyCheck(["src/shared/configKeys.json"]), true);
	assert.equal(needsKeyCheck(["src/shared/syncCategories.json"]), true);
	assert.equal(
		needsKeyCheck(["src-tauri/risuko-engine/src/config/defaults.rs"]),
		true,
	);
	assert.equal(needsKeyCheck(["scripts/config-key-exceptions.json"]), true);
	assert.equal(needsKeyCheck(["scripts/check-config-keys.mjs"]), true);
	assert.equal(
		needsKeyCheck(["README.md", "src/shared/configKeys.json", "a.mjs"]),
		true,
	);
});

test("the key check is skipped for unrelated files", () => {
	assert.equal(needsKeyCheck(["README.md", "scripts/pre-commit.mjs"]), false);
	assert.equal(
		needsKeyCheck(["src-tauri/risuko-engine/src/config/mod.rs"]),
		false,
	);
	assert.equal(needsKeyCheck(["src-tauri/risuko-desktop/src/lib.rs"]), false);
	assert.equal(needsKeyCheck([]), false);
});
