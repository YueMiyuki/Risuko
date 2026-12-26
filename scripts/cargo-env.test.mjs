import assert from "node:assert/strict";
import { join, resolve } from "node:path";
import test from "node:test";

import {
	buildCargoEnv,
	cargoProfile,
	cargoTargets,
	detectFastLinker,
	detectSccache,
	detectToolchain,
	mergeRustflags,
	withBuildStd,
} from "./cargo-env.mjs";

const NIGHTLY_FLAGS =
	"-Z merge-functions=aliases -Z fmt-debug=shallow -Z location-detail=none";

function env(argv, host, extra = {}) {
	return buildCargoEnv({
		argv,
		baseEnv: {},
		toolchain: { host, isNightly: true, sysroot: "", canTrimPaths: true },
		findLinker: () => null,
		...extra,
	});
}

test("profile and targets are read only from cargo's own options", () => {
	assert.equal(cargoProfile(["cargo", "build"]), "dev");
	assert.equal(cargoProfile(["cargo", "build", "--release"]), "release");
	assert.equal(cargoProfile(["cargo", "b", "--profile=x"]), "x");
	assert.equal(cargoProfile(["cargo", "run", "--", "--release"]), "dev");
	assert.deepEqual(
		cargoTargets([
			"cargo",
			"--target",
			"x86_64-unknown-linux-gnu.2.17",
			"--target=aarch64-linux-android",
			"--",
			"--target",
			"ignored",
		]),
		["x86_64-unknown-linux-gnu", "aarch64-linux-android"],
	);
});

test("release size flags differ per platform and stay off debug builds", () => {
	const flagsOf = (argv, host, key) =>
		env(argv, host)[`CARGO_TARGET_${key}_RUSTFLAGS`];
	const release = ["cargo", "build", "--release"];

	assert.equal(
		flagsOf(release, "aarch64-apple-darwin", "AARCH64_APPLE_DARWIN"),
		`-Z threads=0 -C force-unwind-tables=no -C llvm-args=-enable-machine-outliner=always ${NIGHTLY_FLAGS} -C link-arg=-Wl,-dead_strip`,
	);
	assert.equal(
		flagsOf(release, "x86_64-pc-windows-msvc", "X86_64_PC_WINDOWS_MSVC"),
		`-Z threads=0 -C target-feature=+crt-static ${NIGHTLY_FLAGS}`,
	);
	assert.equal(
		flagsOf(
			[...release, "--target", "i686-linux-android"],
			"x",
			"I686_LINUX_ANDROID",
		),
		`-Z threads=0 -C force-unwind-tables=no ${NIGHTLY_FLAGS} -C link-arg=-Wl,--gc-sections -C link-arg=-Wl,--icf=all`,
	);
	assert.equal(
		flagsOf(["cargo", "build"], "aarch64-apple-darwin", "AARCH64_APPLE_DARWIN"),
		"-Z threads=0",
	);
});

test("zigbuild keeps its own linker", () => {
	const argv = ["cargo", "zigbuild", "--target", "x86_64-unknown-linux-gnu"];
	const built = env(argv, "x86_64-unknown-linux-gnu", {
		findLinker: () => ({ linker: "clang", flags: ["-C", "x"] }),
	});
	assert.equal(built.CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER, undefined);
	assert.equal(
		built.CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS,
		"-Z threads=0",
	);
});

test("settings of the caller are never overridden", () => {
	const own = env(["cargo", "build", "--release"], "aarch64-apple-darwin", {
		baseEnv: {
			RUSTFLAGS: "-C target-cpu=native",
			CARGO_TARGET_DIR: "out",
			LIBSQLITE3_FLAGS: "-DX",
			CARGO_PROFILE_RELEASE_TRIM_PATHS: "none",
		},
		cwd: "/work",
	});
	assert.equal(own.CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS, undefined);
	const windows = env(["cargo", "build"], "x86_64-pc-windows-msvc", {
		baseEnv: { RUSTFLAGS: "-C debuginfo=0" },
		findLinker: () => ({ linker: "rust-lld.exe", flags: [] }),
	});
	assert.equal(
		windows.CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER,
		"rust-lld.exe",
	);
	assert.equal(own.CARGO_TARGET_DIR, resolve("/work", "out"));
	assert.equal(own.LIBSQLITE3_FLAGS, "-DX");
	assert.equal(own.CARGO_PROFILE_RELEASE_TRIM_PATHS, "none");
	assert.equal(
		mergeRustflags("-Z threads=4 -C link-arg=-fuse-ld=mold", [
			"-Z",
			"threads=0",
			"-C",
			"link-arg=-fuse-ld=lld",
			"-C",
			"link-arg=-Wl,--icf=all",
		]),
		"-Z threads=4 -C link-arg=-fuse-ld=mold -C link-arg=-Wl,--icf=all",
	);
});

test("release trims paths and unused SQLite modules, release-fast keeps paths", () => {
	const full = env(["cargo", "build", "--release"], "x");
	assert.equal(full.CARGO_PROFILE_RELEASE_TRIM_PATHS, "all");
	assert.match(full.LIBSQLITE3_FLAGS, /-DSQLITE_OMIT_LOAD_EXTENSION/);

	const fast = env(["cargo", "build", "--profile", "release-fast"], "x");
	assert.equal(fast.CARGO_PROFILE_RELEASE_TRIM_PATHS, undefined);
	assert.match(fast.LIBSQLITE3_FLAGS, /-USQLITE_ENABLE_FTS5/);

	assert.equal(env(["cargo", "build"], "x").LIBSQLITE3_FLAGS, undefined);
	const toolchain = (release) =>
		detectToolchain((args) => (args[0] === "-vV" ? `release: ${release}` : ""));
	assert.equal(toolchain("1.99.1").canTrimPaths, false);
	assert.equal(toolchain("1.101.0-nightly").canTrimPaths, true);
});

test("build-std and the host target go only into strict release builds", () => {
	const toolchain = {
		host: "aarch64-apple-darwin",
		isNightly: true,
		hasRustSrc: true,
	};
	const buildStd = [
		"-Z",
		"build-std=std,panic_abort",
		"-Z",
		"build-std-features=optimize_for_size",
	];
	assert.deepEqual(
		withBuildStd(["cargo", "build", "--release", "--", "a"], toolchain, {}),
		{
			argv: [
				"cargo",
				"build",
				"--release",
				"--target",
				"aarch64-apple-darwin",
				...buildStd,
				"--",
				"a",
			],
			injectedTarget: "aarch64-apple-darwin",
		},
	);
	const zig = ["cargo", "zigbuild", "--profile", "release", "--target", "t"];
	assert.deepEqual(withBuildStd(zig, toolchain, {}), {
		argv: [...zig, ...buildStd],
		injectedTarget: "",
	});
	for (const [argv, tools, own] of [
		[["cargo", "build", "--profile", "release-fast"], toolchain, {}],
		[["cargo", "test", "--release"], toolchain, {}],
		[["cargo", "build", "--release"], { ...toolchain, hasRustSrc: false }, {}],
		[["cargo", "build", "--release"], toolchain, { RISUKO_NO_BUILD_STD: "1" }],
	]) {
		assert.deepEqual(withBuildStd(argv, tools, own).argv, argv);
	}
});

test("sccache is skipped on Windows below 0.20 and when turned off", () => {
	const detect = (version, extra = {}) =>
		detectSccache({
			env: {},
			platform: "win32",
			find: () => "sccache.exe",
			readVersion: () => `sccache ${version}`,
			...extra,
		});
	assert.equal(detect("0.18.0"), "");
	assert.equal(detect("0.20.1"), "sccache.exe");
	assert.equal(detect("1.0.0"), "sccache.exe");
	assert.equal(detect("0.20.1", { env: { RISUKO_NO_SCCACHE: "1" } }), "");
});

test("the fastest linker is picked per OS and never for cross targets", () => {
	const linux = "x86_64-unknown-linux-gnu";
	const pick = (options) =>
		detectFastLinker({
			platform: "linux",
			target: linux,
			host: linux,
			sysroot: "/rust",
			find: () => "",
			fileExists: () => false,
			...options,
		});
	assert.equal(pick({ find: (name) => name }).linker, "clang");
	assert.ok(
		pick({ fileExists: () => true }).flags.includes("link-arg=-fuse-ld=lld"),
	);
	assert.equal(pick({ target: "aarch64-linux-android" }), null);
	assert.equal(
		pick({
			platform: "win32",
			target: "x86_64-pc-windows-msvc",
			host: "x86_64-pc-windows-msvc",
			fileExists: (path) => path.endsWith("rust-lld.exe"),
		}).linker,
		join(
			"/rust",
			"lib",
			"rustlib",
			"x86_64-pc-windows-msvc",
			"bin",
			"rust-lld.exe",
		),
	);
});
