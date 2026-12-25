import assert from "node:assert/strict";
import { join } from "node:path";
import test from "node:test";

import {
	buildCargoEnv,
	detectFastLinker,
	detectRustcInfo,
	detectSccache,
	isReleaseCargoArgs,
	isStrictReleaseCargoArgs,
	isWindowsSafeSccacheVersion,
	mergeRustflags,
	parseSccacheVersion,
	parseTargetsFromArgs,
	prepareCargoArgs,
	targetTripleToEnvKey,
} from "./cargo-env.mjs";

test("converts target triples to Cargo env variable prefixes", () => {
	assert.equal(
		targetTripleToEnvKey("x86_64-unknown-linux-gnu"),
		"X86_64_UNKNOWN_LINUX_GNU",
	);
	assert.equal(
		targetTripleToEnvKey("aarch64-apple-darwin"),
		"AARCH64_APPLE_DARWIN",
	);
});

test("parses single and multiple --target flags before -- separator", () => {
	assert.deepEqual(
		parseTargetsFromArgs([
			"cargo",
			"build",
			"--target",
			"aarch64-linux-android",
			"--target=x86_64-linux-android",
			"--",
			"--target",
			"ignored",
		]),
		["aarch64-linux-android", "x86_64-linux-android"],
	);
});

test("requires sccache >= 0.20.0 on Windows to avoid response file failures", () => {
	assert.deepEqual(parseSccacheVersion("sccache 0.20.1"), [0, 20, 1]);
	assert.equal(isWindowsSafeSccacheVersion([0, 20, 0]), true);
	assert.equal(isWindowsSafeSccacheVersion([0, 20, 1]), true);
	assert.equal(isWindowsSafeSccacheVersion([0, 18, 0]), false);
	assert.equal(isWindowsSafeSccacheVersion(null), false);

	assert.equal(
		detectSccache({
			env: {},
			platform: "win32",
			which: () => "C:\\bin\\sccache.exe",
			readVersion: () => "sccache 0.18.0",
		}),
		"",
	);
	assert.equal(
		detectSccache({
			env: {},
			platform: "win32",
			which: () => "C:\\bin\\sccache.exe",
			readVersion: () => "sccache 0.20.1",
		}),
		"C:\\bin\\sccache.exe",
	);
	assert.equal(
		detectSccache({
			env: { RISUKO_NO_SCCACHE: "1" },
			platform: "darwin",
			which: () => "/opt/homebrew/bin/sccache",
		}),
		"",
	);
});

test("detects fastest linker per OS without overriding incompatible cross targets", () => {
	assert.deepEqual(
		detectFastLinker({
			platform: "linux",
			target: "x86_64-unknown-linux-gnu",
			host: "x86_64-unknown-linux-gnu",
			which: (cmd) =>
				cmd === "clang" || cmd === "mold" ? `/usr/bin/${cmd}` : "",
		}),
		{ linker: "clang", flags: ["-C", "link-arg=-fuse-ld=mold"] },
	);

	assert.deepEqual(
		detectFastLinker({
			platform: "linux",
			target: "x86_64-unknown-linux-gnu",
			host: "x86_64-unknown-linux-gnu",
			sysroot: "/rust",
			which: () => "",
			fileExists: (p) => p.endsWith("ld.lld"),
		}),
		{
			linker: "",
			flags: [
				"-C",
				"link-arg=-B/rust/lib/rustlib/x86_64-unknown-linux-gnu/bin/gcc-ld",
				"-C",
				"link-arg=-fuse-ld=lld",
			],
		},
	);

	assert.equal(
		detectFastLinker({
			platform: "linux",
			target: "aarch64-linux-android",
			host: "x86_64-unknown-linux-gnu",
			which: () => "/usr/bin/mold",
		}),
		null,
	);

	assert.deepEqual(
		detectFastLinker({
			platform: "win32",
			target: "x86_64-pc-windows-msvc",
			host: "x86_64-pc-windows-msvc",
			which: (cmd) => (cmd === "lld-link" ? "C:\\LLVM\\bin\\lld-link.exe" : ""),
		}),
		{ linker: "C:\\LLVM\\bin\\lld-link.exe", flags: [] },
	);

	assert.deepEqual(
		detectFastLinker({
			platform: "win32",
			target: "x86_64-pc-windows-msvc",
			host: "x86_64-pc-windows-msvc",
			sysroot: "/rust",
			which: () => "",
			fileExists: (p) => p.endsWith("rust-lld.exe"),
		}),
		{
			linker: join(
				"/rust",
				"lib",
				"rustlib",
				"x86_64-pc-windows-msvc",
				"bin",
				"rust-lld.exe",
			),
			flags: [],
		},
	);

	assert.equal(
		detectFastLinker({
			platform: "darwin",
			target: "aarch64-apple-darwin",
			host: "aarch64-apple-darwin",
		}),
		null,
	);
});

test("merges rustflags without duplicating linker or threads overrides", () => {
	assert.equal(
		mergeRustflags("-C link-arg=-Wl,-z,max-page-size=16384", [
			"-Z",
			"threads=0",
		]),
		"-C link-arg=-Wl,-z,max-page-size=16384 -Z threads=0",
	);
	assert.equal(
		mergeRustflags("-Z threads=4", ["-Z", "threads=0"]),
		"-Z threads=4",
	);
	assert.equal(
		mergeRustflags("-C link-arg=-fuse-ld=mold", [
			"-C",
			"link-arg=-fuse-ld=lld",
		]),
		"-C link-arg=-fuse-ld=mold",
	);
});

test("buildCargoEnv wires sccache, nightly threads, and target linker without clobbering globals", () => {
	const env = buildCargoEnv({
		baseEnv: {},
		argv: ["cargo", "build", "--release"],
		basedirs: "/repo/Risuko",
		platform: "linux",
		host: "x86_64-unknown-linux-gnu",
		isNightly: true,
		sccachePath: "/usr/bin/sccache",
		linkerResolver: () => ({
			linker: "clang",
			flags: ["-C", "link-arg=-fuse-ld=mold"],
		}),
	});
	assert.equal(env.RUSTC_WRAPPER, "/usr/bin/sccache");
	assert.equal(env.SCCACHE_ALLOW_INCREMENTAL, "1");
	assert.equal(env.SCCACHE_DIRECT, "true");
	assert.equal(env.SCCACHE_BASEDIRS, "/repo/Risuko");
	assert.equal(env.CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER, "clang");
	assert.equal(
		env.CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS,
		"-Z threads=0 -C link-arg=-fuse-ld=mold -C force-unwind-tables=no -C llvm-args=-enable-machine-outliner=always -Z merge-functions=aliases -Z fmt-debug=shallow -Z location-detail=none -C link-arg=-Wl,--gc-sections -C link-arg=-Wl,--icf=all",
	);

	const preserved = buildCargoEnv({
		baseEnv: { RUSTFLAGS: "-C target-cpu=native" },
		argv: ["cargo", "build"],
		platform: "darwin",
		host: "aarch64-apple-darwin",
		isNightly: true,
		linkerResolver: () => null,
	});
	assert.equal(
		preserved.CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS,
		undefined,
	);
	assert.equal(preserved.RUSTFLAGS, "-C target-cpu=native");
});

test("applies release size flags only on release and release-fast builds", () => {
	assert.equal(isReleaseCargoArgs(["cargo", "build"]), false);
	assert.equal(isReleaseCargoArgs(["cargo", "build", "--release"]), true);
	assert.equal(
		isReleaseCargoArgs(["cargo", "build", "--profile", "release-fast"]),
		true,
	);
	assert.equal(
		isReleaseCargoArgs(["cargo", "build", "--", "--release"]),
		false,
	);

	const dbg = buildCargoEnv({
		baseEnv: {},
		argv: ["cargo", "build"],
		platform: "darwin",
		host: "aarch64-apple-darwin",
		isNightly: true,
		linkerResolver: () => null,
	});
	assert.equal(dbg.CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS, "-Z threads=0");

	const rel = buildCargoEnv({
		baseEnv: {},
		argv: ["cargo", "build", "--release"],
		platform: "darwin",
		host: "aarch64-apple-darwin",
		isNightly: true,
		linkerResolver: () => null,
	});
	assert.equal(
		rel.CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS,
		"-Z threads=0 -C force-unwind-tables=no -C llvm-args=-enable-machine-outliner=always -Z merge-functions=aliases -Z fmt-debug=shallow -Z location-detail=none -C link-arg=-Wl,-dead_strip",
	);

	const winRel = buildCargoEnv({
		baseEnv: {},
		argv: ["cargo", "build", "--release"],
		platform: "win32",
		host: "x86_64-pc-windows-msvc",
		isNightly: true,
		linkerResolver: () => null,
	});
	assert.equal(
		winRel.CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS,
		"-Z threads=0 -C target-feature=+crt-static -Z merge-functions=aliases -Z fmt-debug=shallow -Z location-detail=none",
	);

	const winDbg = buildCargoEnv({
		baseEnv: {},
		argv: ["cargo", "build"],
		platform: "win32",
		host: "x86_64-pc-windows-msvc",
		isNightly: true,
		linkerResolver: () => null,
	});
	assert.equal(
		winDbg.CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS,
		"-Z threads=0",
	);

	const winArmRel = buildCargoEnv({
		baseEnv: { RISUKO_NO_SIZE_FLAGS: "1" },
		argv: [
			"cargo",
			"build",
			"--release",
			"--target",
			"aarch64-pc-windows-msvc",
		],
		platform: "win32",
		host: "x86_64-pc-windows-msvc",
		isNightly: false,
		linkerResolver: () => null,
	});
	assert.equal(
		winArmRel.CARGO_TARGET_AARCH64_PC_WINDOWS_MSVC_RUSTFLAGS,
		"-C target-feature=+crt-static",
	);

	const androidX86Rel = buildCargoEnv({
		baseEnv: {},
		argv: ["cargo", "build", "--release", "--target", "i686-linux-android"],
		platform: "linux",
		host: "x86_64-unknown-linux-gnu",
		isNightly: true,
		linkerResolver: () => null,
	});
	assert.equal(
		androidX86Rel.CARGO_TARGET_I686_LINUX_ANDROID_RUSTFLAGS,
		"-Z threads=0 -C force-unwind-tables=no -Z merge-functions=aliases -Z fmt-debug=shallow -Z location-detail=none -C link-arg=-Wl,--gc-sections -C link-arg=-Wl,--icf=all",
	);
});

test("release builds trim build paths and unused SQLite modules", () => {
	const env = (argv, baseEnv = {}, canTrimPaths = true) =>
		buildCargoEnv({
			baseEnv,
			argv,
			canTrimPaths,
			linkerResolver: () => null,
		});

	for (const argv of [
		["cargo", "build", "--release"],
		["cargo", "build", "--profile", "release"],
		["cargo", "build", "--profile", "release-fast"],
	]) {
		const rel = env(argv);
		assert.match(rel.LIBSQLITE3_FLAGS, /-USQLITE_ENABLE_FTS5/);
		assert.match(rel.LIBSQLITE3_FLAGS, /-DSQLITE_OMIT_LOAD_EXTENSION/);
		assert.equal(
			rel.CARGO_PROFILE_RELEASE_TRIM_PATHS,
			argv.includes("release-fast") ? undefined : "all",
		);
	}

	const dbg = env(["cargo", "build"]);
	assert.equal(dbg.CARGO_PROFILE_RELEASE_TRIM_PATHS, undefined);
	assert.equal(dbg.LIBSQLITE3_FLAGS, undefined);

	const own = env(["cargo", "build", "--release"], {
		CARGO_PROFILE_RELEASE_TRIM_PATHS: "none",
		LIBSQLITE3_FLAGS: "-DSQLITE_DEFAULT_MEMSTATUS=0",
	});
	assert.equal(own.CARGO_PROFILE_RELEASE_TRIM_PATHS, "none");
	assert.equal(own.LIBSQLITE3_FLAGS, "-DSQLITE_DEFAULT_MEMSTATUS=0");

	const full = env(["cargo", "build", "--release"], {
		RISUKO_NO_SIZE_FLAGS: "1",
	});
	assert.equal(full.LIBSQLITE3_FLAGS, undefined);

	const old = env(["cargo", "build", "--release"], {}, false);
	assert.equal(old.CARGO_PROFILE_RELEASE_TRIM_PATHS, undefined);
});

test("only cargo 1.101 and later is asked to trim paths", () => {
	const canTrim = (release) =>
		detectRustcInfo({
			env: {},
			readCommand: () => `host: x\nrelease: ${release}`,
		}).canTrimPaths;
	assert.equal(canTrim("1.99.1"), false);
	assert.equal(canTrim("1.101.0-nightly"), true);
	assert.equal(canTrim("1.102.0"), true);
});

test("prepareCargoArgs injects build-std and host target only for strict release builds with rust-src", () => {
	assert.equal(isStrictReleaseCargoArgs(["cargo", "build", "--release"]), true);
	assert.equal(
		isStrictReleaseCargoArgs(["cargo", "build", "--profile", "release"]),
		true,
	);
	assert.equal(
		isStrictReleaseCargoArgs(["cargo", "build", "--profile", "release-fast"]),
		false,
	);

	const injected = prepareCargoArgs({
		argv: ["cargo", "build", "--release", "--bin", "risuko"],
		host: "aarch64-apple-darwin",
		isNightly: true,
		hasRustSrc: true,
		baseEnv: {},
	});
	assert.equal(injected.injectedHostTarget, "aarch64-apple-darwin");
	assert.deepEqual(injected.argv, [
		"cargo",
		"build",
		"--release",
		"--bin",
		"risuko",
		"--target",
		"aarch64-apple-darwin",
		"-Z",
		"build-std=std,panic_abort",
		"-Z",
		"build-std-features=optimize_for_size",
	]);

	const explicitTarget = prepareCargoArgs({
		argv: ["cargo", "build", "--release", "--target", "x86_64-apple-darwin"],
		host: "aarch64-apple-darwin",
		isNightly: true,
		hasRustSrc: true,
		baseEnv: {},
	});
	assert.equal(explicitTarget.injectedHostTarget, "");
	assert.deepEqual(explicitTarget.argv, [
		"cargo",
		"build",
		"--release",
		"--target",
		"x86_64-apple-darwin",
		"-Z",
		"build-std=std,panic_abort",
		"-Z",
		"build-std-features=optimize_for_size",
	]);

	const fast = prepareCargoArgs({
		argv: ["cargo", "build", "--profile", "release-fast"],
		host: "aarch64-apple-darwin",
		isNightly: true,
		hasRustSrc: true,
		baseEnv: {},
	});
	assert.equal(fast.injectedHostTarget, "");
	assert.deepEqual(fast.argv, ["cargo", "build", "--profile", "release-fast"]);

	const noSrc = prepareCargoArgs({
		argv: ["cargo", "build", "--release"],
		host: "aarch64-apple-darwin",
		isNightly: true,
		hasRustSrc: false,
		baseEnv: {},
	});
	assert.equal(noSrc.injectedHostTarget, "");
	assert.deepEqual(noSrc.argv, ["cargo", "build", "--release"]);
});
