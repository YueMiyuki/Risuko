import assert from "node:assert/strict";
import { test } from "node:test";
import { bytesToSize } from "./format.ts";

test("treats negative byte counts as zero", () => {
	assert.equal(bytesToSize(-1), "0 KB");
});

test("scales to the largest unit that fits", () => {
	assert.equal(bytesToSize(512), "512 B");
	assert.equal(bytesToSize(1536), "1.5 KB");
	assert.equal(bytesToSize(5 * 1024 ** 3, 2), "5.00 GB");
});

test("marks sizes as left-to-right when the page reads right-to-left", (t) => {
	const scope = globalThis as { document?: unknown };
	const previous = scope.document;
	scope.document = { documentElement: { dir: "rtl" } };
	t.after(() => {
		scope.document = previous;
	});
	assert.equal(bytesToSize(1536), "\u200E1.5 KB");
	assert.equal(bytesToSize(0), "\u200E0 KB");
});
