import assert from "node:assert/strict";
import { join } from "node:path";
import test from "node:test";

import {
	androidTargetEnv,
	isDebugInvocation,
	parseArgs,
	resolveNdkHome,
} from "./android-env.mjs";

test("a requested NDK version beats the ANDROID_NDK_HOME of a CI image", () => {
	const env = {
		ANDROID_NDK_HOME: "/image/ndk/27.3",
		ANDROID_NDK_VERSION: "27.2",
	};
	const pinned = join("/sdk", "ndk", "27.2");
	assert.equal(
		resolveNdkHome(env, "/sdk", () => true),
		pinned,
	);
	assert.equal(
		resolveNdkHome(env, "/sdk", () => false),
		"/image/ndk/27.3",
	);
	assert.equal(
		resolveNdkHome({ ANDROID_NDK_HOME: "/own" }, "/sdk", () => true),
		"/own",
	);
});

test("targets get their toolchain, 16 KB pages and release size flags", () => {
	const env = androidTargetEnv({
		llvmBin: "/llvm",
		platform: "linux",
		isNightly: true,
		baseEnv: {},
	});
	assert.equal(
		env.CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER,
		join("/llvm", "aarch64-linux-android24-clang"),
	);
	assert.equal(
		env.CC_armv7_linux_androideabi,
		join("/llvm", "armv7a-linux-androideabi24-clang"),
	);
	assert.match(
		env.CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS,
		/max-page-size=16384.*force-unwind-tables=no.*--icf=all/,
	);
	assert.doesNotMatch(
		env.CARGO_TARGET_ARMV7_LINUX_ANDROIDEABI_RUSTFLAGS,
		/max-page-size/,
	);
	assert.doesNotMatch(env.CARGO_TARGET_I686_LINUX_ANDROID_RUSTFLAGS, /outline/);

	const debug = androidTargetEnv({
		llvmBin: "/llvm",
		isDebug: true,
		baseEnv: {},
	});
	assert.equal(debug.CARGO_TARGET_ARMV7_LINUX_ANDROIDEABI_RUSTFLAGS, undefined);
});

test("debug builds are recognised from the profile and the command", () => {
	assert.equal(isDebugInvocation(["cargo", "build"], "release"), true);
	assert.equal(
		isDebugInvocation(["cargo", "build", "--release"], "release"),
		false,
	);
	assert.equal(
		isDebugInvocation(["gradlew", ":app:assembleArm64Debug"], "release"),
		true,
	);
	assert.equal(isDebugInvocation(["gradlew", ":app:a"], "debug"), true);
});

test("prebuild options are taken out of the command", () => {
	const options = parseArgs([
		"--cargo-targets",
		"all",
		"--cargo-profile",
		"release-fast",
		"./android/gradlew",
		"-p",
		"android",
	]);
	assert.equal(options.targets.length, 4);
	assert.equal(options.profile, "release-fast");
	assert.deepEqual(options.command, ["./android/gradlew", "-p", "android"]);
});
