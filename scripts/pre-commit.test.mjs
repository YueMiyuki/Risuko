import assert from "node:assert/strict";
import { test } from "node:test";
import { checksFor, splitStaged } from "./pre-commit.mjs";

const names = (...files) => checksFor(files).map((check) => check.name);

test("fully staged files are re-staged and partly staged ones are left alone", () => {
	assert.deepEqual(
		splitStaged(["a.mjs", "b.mjs", "c.mjs"], ["b.mjs", "unrelated.mjs"]),
		{ restage: ["a.mjs", "c.mjs"], skipped: ["b.mjs"] },
	);
});

test("each check runs when a commit touches what it reads", () => {
	assert.deepEqual(names("src/shared/configKeys.json"), ["config keys"]);
	assert.deepEqual(names("src/shared/locales/en-US/task.json"), ["locales"]);
	assert.deepEqual(names(".github/actions/gate/action.yml"), ["invariants"]);
	assert.deepEqual(names("docs/CONTRIBUTING.md"), ["invariants"]);
	assert.deepEqual(names("android/app/build.gradle.kts"), ["invariants"]);
	assert.deepEqual(names("crates/risuko-engine/src/config/defaults.rs"), [
		"config keys",
		"invariants",
		"rustfmt",
	]);
	assert.deepEqual(names("LICENSE"), []);
});
