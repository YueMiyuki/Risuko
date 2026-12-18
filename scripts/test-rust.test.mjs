import assert from "node:assert/strict";
import { join } from "node:path";
import test from "node:test";
import {
	depInfoPath,
	failedTests,
	failureText,
	jobArgs,
	packageTotals,
	parseDepInfo,
	parseRerunPaths,
	parseSummary,
	parseTestList,
	prunePasses,
} from "./test-rust.mjs";

test("adds up every summary a process printed", () => {
	const output = [
		"test a ... ok",
		"test result: ok. 12 passed; 0 failed; 1 ignored; 0 measured; 3 filtered out; finished in 0.10s",
		"test result: FAILED. 4 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.10s",
	].join("\n");
	assert.deepEqual(parseSummary(output), {
		passed: 16,
		failed: 2,
		ignored: 1,
	});
});

test("runs one test by its exact name, or a whole binary without the quiet ones", () => {
	assert.deepEqual(jobArgs({ test: "a::b" }), ["--exact", "a::b"]);
	assert.deepEqual(jobArgs({ skip: ["slow", "slower"] }), [
		"--exact",
		"--skip",
		"slow",
		"--skip",
		"slower",
	]);
	assert.deepEqual(jobArgs({ skip: [] }), []);
	assert.deepEqual(jobArgs({}), []);
});

test("names the tests a process reported as failed", () => {
	const output = [
		"test a::ok ... ok",
		"test a::broken ... FAILED",
		"test a::quiet - should panic ... FAILED\r",
		"test result: FAILED. 1 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.10s",
	].join("\n");
	assert.deepEqual(failedTests(output), ["a::broken", "a::quiet"]);
	assert.deepEqual(failedTests("test a ... ok"), []);
});

test("reads test names and skips benchmarks", () => {
	assert.deepEqual(
		parseTestList("engine::a: test\r\nengine::b: test\nslow: benchmark\n"),
		["engine::a", "engine::b"],
	);
});

test("shows the failures, or the end of the output when a process died", () => {
	assert.equal(
		failureText("test a ... FAILED\n\nfailures:\n\n---- a stdout ----\nboom"),
		"failures:\n\n---- a stdout ----\nboom",
	);
	assert.equal(failureText("running 1 test\nabort"), "running 1 test\nabort");
});

test("reads files from dep-info with spaces and Windows drives", () => {
	assert.deepEqual(
		parseDepInfo(
			[
				"/t/out/a.d: src/lib.rs src/with\\ space.rs /abs/x.json",
				"",
				"src/lib.rs:",
				"# env-dep:CARGO_PKG_VERSION=1: 2",
			].join("\n"),
		),
		["src/lib.rs", "src/with space.rs", "/abs/x.json"],
	);
	assert.deepEqual(parseDepInfo("C:\\t\\a.d: C:\\r\\src\\lib.rs\r\n"), [
		"C:\\r\\src\\lib.rs",
	]);
});

test("reads both spellings of rerun-if-changed", () => {
	assert.deepEqual(
		parseRerunPaths(
			"cargo:rerun-if-changed=a.json\r\ncargo::rerun-if-changed=../b dir\ncargo:rustc-cfg=x\n",
		),
		["a.json", "../b dir"],
	);
});

test("finds the dep-info next to an artifact", () => {
	assert.equal(
		depInfoPath(join("out", "libutil-1.rlib")),
		join("out", "util-1.d"),
	);
	assert.equal(
		depInfoPath(join("out", "swarm-2.exe")),
		join("out", "swarm-2.d"),
	);
	assert.equal(depInfoPath(join("out", "swarm-2")), join("out", "swarm-2.d"));
});

test("a package passes only when something ran and all of it passed", () => {
	const ok = { ok: true, passed: 2, failed: 0, ignored: 1 };
	assert.equal(packageTotals([]).ok, false);
	assert.deepEqual(packageTotals([ok, ok]), {
		ok: true,
		passed: 4,
		failed: 0,
		ignored: 2,
	});
	assert.equal(
		packageTotals([ok, { ok: false, passed: 0, failed: 0, ignored: 0 }]).ok,
		false,
	);
});

test("keeps the newest passes", () => {
	assert.deepEqual(
		prunePasses({ a: { at: 1 }, b: { at: 3 }, c: { at: 2 } }, 2),
		{ b: { at: 3 }, c: { at: 2 } },
	);
});
