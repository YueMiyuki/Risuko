import assert from "node:assert/strict";
import { test } from "node:test";
import {
	needsInvariantCheck,
	needsKeyCheck,
	needsLocaleCheck,
	needsRustFmtCheck,
	splitStaged,
} from "./pre-commit.mjs";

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
		needsKeyCheck(["crates/risuko-engine/src/config/defaults.rs"]),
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
		needsKeyCheck(["crates/risuko-engine/src/config/mod.rs"]),
		false,
	);
	assert.equal(needsKeyCheck(["crates/risuko-desktop/src/lib.rs"]), false);
	assert.equal(needsKeyCheck([]), false);
});

test("the locale check runs when locale files or baseline change", () => {
	assert.equal(needsLocaleCheck(["src/shared/locales/en-US/task.json"]), true);
	assert.equal(needsLocaleCheck(["scripts/locale-baseline.json"]), true);
	assert.equal(needsLocaleCheck(["scripts/check-locales.mjs"]), true);
	assert.equal(needsLocaleCheck(["README.md"]), false);
});

test("the invariant check runs when manifests, workflows, or docs change", () => {
	assert.equal(needsInvariantCheck(["crates/Cargo.toml"]), true);
	assert.equal(needsInvariantCheck([".github/workflows/ci.yml"]), true);
	assert.equal(needsInvariantCheck(["docs/CONTRIBUTING.md"]), true);
	assert.equal(
		needsInvariantCheck(["crates/risuko-desktop/src/lib.rs"]),
		false,
	);
});

test("the rustfmt check runs when Rust files change", () => {
	assert.equal(needsRustFmtCheck(["crates/risuko-engine/src/lib.rs"]), true);
	assert.equal(
		needsRustFmtCheck(["README.md", "scripts/pre-commit.mjs"]),
		false,
	);
});
