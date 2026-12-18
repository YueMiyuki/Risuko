import assert from "node:assert/strict";
import test from "node:test";
import {
	liveUnits,
	snapshot,
	unchangedPaths,
	withJsonMessages,
} from "./target-cache.mjs";

const before = Object.fromEntries(
	snapshot(
		new Map([
			["src/shared/a.json", "1"],
			["src/shared/b.json", "2"],
			["crates/lib.rs", "3"],
		]),
	),
);

test("an edit marks only that file as changed", () => {
	const after = snapshot(
		new Map([
			["src/shared/a.json", "1"],
			["src/shared/b.json", "new"],
			["crates/lib.rs", "3"],
		]),
	);
	assert.deepEqual(unchangedPaths(before, after).sort(), [
		"crates/",
		"crates/lib.rs",
		"src/",
		"src/shared/",
		"src/shared/a.json",
	]);
});

test("adding or removing a file changes its directory", () => {
	const added = snapshot(
		new Map([
			["src/shared/a.json", "1"],
			["src/shared/b.json", "2"],
			["src/shared/c.json", "4"],
			["crates/lib.rs", "3"],
		]),
	);
	assert.ok(!unchangedPaths(before, added).includes("src/shared/"));
	const removed = snapshot(
		new Map([
			["src/shared/a.json", "1"],
			["crates/lib.rs", "3"],
		]),
	);
	assert.ok(!unchangedPaths(before, removed).includes("src/shared/"));
	assert.ok(unchangedPaths(before, removed).includes("crates/"));
});

test("keeps the units cargo reported inside the target directory", () => {
	const live = liveUnits(
		[
			{
				reason: "compiler-artifact",
				filenames: ["/t/debug/build/util/aa/out/libutil.rlib"],
			},
			{
				reason: "build-script-executed",
				out_dir: "/t/debug/build/ring/bb/out",
			},
			{
				reason: "compiler-artifact",
				filenames: ["/elsewhere/debug/build/x/cc/out/libx.rlib"],
			},
			{ reason: "build-finished", success: true },
		],
		"/t",
	);
	assert.deepEqual([...live], ["debug/build/util/aa", "debug/build/ring/bb"]);
});

test("asks cargo for messages before the arguments for clippy", () => {
	assert.deepEqual(
		withJsonMessages(["cargo", "clippy", "--", "-D", "warnings"]),
		["cargo", "clippy", "--message-format=json", "--", "-D", "warnings"],
	);
	assert.deepEqual(withJsonMessages(["cargo", "build"]), [
		"cargo",
		"build",
		"--message-format=json",
	]);
});
