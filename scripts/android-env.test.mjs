import assert from "node:assert/strict";
import { join } from "node:path";
import test from "node:test";

import {
	buildAndroidTargetEnv,
	isDebugAndroidInvocation,
	prepareAndroidCommandArgs,
	shouldCleanAndroidJniLibs,
} from "./android-env.mjs";

test("detects debug vs release invocations for Gradle and Cargo commands", () => {
	assert.equal(
		isDebugAndroidInvocation({
			args: ["./android/gradlew", "-p", "android", ":app:assembleArm64Debug"],
		}),
		true,
	);
	assert.equal(
		isDebugAndroidInvocation({
			args: ["./android/gradlew", "-p", "android", ":app:assembleArm64Release"],
		}),
		false,
	);
	assert.equal(
		isDebugAndroidInvocation({
			prebuildProfile: "debug",
			args: ["./android/gradlew", "-p", "android", ":app:assembleArm64Release"],
		}),
		true,
	);
	assert.equal(
		isDebugAndroidInvocation({
			args: [
				"cargo",
				"build",
				"--target",
				"aarch64-linux-android",
				"-p",
				"risuko-cli",
			],
		}),
		true,
	);
	assert.equal(
		isDebugAndroidInvocation({
			args: [
				"cargo",
				"build",
				"--profile",
				"release-fast",
				"--target",
				"aarch64-linux-android",
				"-p",
				"risuko-cli",
			],
		}),
		false,
	);
	assert.equal(
		isDebugAndroidInvocation({
			args: [
				"cargo",
				"build",
				"--release",
				"--target",
				"aarch64-linux-android",
				"-p",
				"risuko-cli",
			],
		}),
		false,
	);
});

test("cleans jniLibs only for Gradle or prebuilt mobile invocations", () => {
	assert.equal(
		shouldCleanAndroidJniLibs({
			prebuildTargets: ["aarch64-linux-android"],
			args: [],
		}),
		true,
	);
	assert.equal(
		shouldCleanAndroidJniLibs({
			prebuildTargets: [],
			args: ["./android/gradlew", "-p", "android", ":app:assembleArm64Debug"],
		}),
		true,
	);
	assert.equal(
		shouldCleanAndroidJniLibs({
			prebuildTargets: [],
			args: [
				"cargo",
				"build",
				"--release",
				"--target",
				"aarch64-linux-android",
				"-p",
				"risuko-cli",
			],
		}),
		false,
	);
	assert.equal(
		shouldCleanAndroidJniLibs({ prebuildTargets: [], args: [] }),
		false,
	);
});

test("buildAndroidTargetEnv configures NDK linkers, 16KB pages, and size flags", () => {
	const rel = buildAndroidTargetEnv({
		llvmBin: "/ndk/bin",
		api: "24",
		platform: "linux",
		isNightly: true,
		isDebugInvocation: false,
		baseEnv: {},
	});
	assert.equal(
		rel.CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER,
		join("/ndk/bin", "aarch64-linux-android24-clang"),
	);
	assert.equal(
		rel.CARGO_TARGET_ARMV7_LINUX_ANDROIDEABI_LINKER,
		join("/ndk/bin", "armv7a-linux-androideabi24-clang"),
	);
	assert.equal(
		rel.CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS,
		"-C link-arg=-Wl,-z,max-page-size=16384 -Z threads=0 -C force-unwind-tables=no -C llvm-args=-enable-machine-outliner=always -C link-arg=-Wl,--gc-sections -C link-arg=-Wl,--icf=all -Z merge-functions=aliases -Z fmt-debug=shallow -Z location-detail=none",
	);
	assert.equal(
		rel.CARGO_TARGET_I686_LINUX_ANDROID_RUSTFLAGS,
		"-Z threads=0 -C force-unwind-tables=no -C link-arg=-Wl,--gc-sections -C link-arg=-Wl,--icf=all -Z merge-functions=aliases -Z fmt-debug=shallow -Z location-detail=none",
	);

	const dbg = buildAndroidTargetEnv({
		llvmBin: "/ndk/bin",
		api: "24",
		platform: "linux",
		isNightly: true,
		isDebugInvocation: true,
		baseEnv: {},
	});
	assert.equal(
		dbg.CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS,
		"-C link-arg=-Wl,-z,max-page-size=16384 -Z threads=0",
	);
	assert.equal(dbg.CARGO_TARGET_I686_LINUX_ANDROID_RUSTFLAGS, "-Z threads=0");
});

test("prepareAndroidCommandArgs adds build-std only for strict release Cargo builds", () => {
	assert.deepEqual(
		prepareAndroidCommandArgs({
			args: [
				"cargo",
				"build",
				"--release",
				"--target",
				"aarch64-linux-android",
				"-p",
				"risuko-cli",
			],
			host: "x86_64-unknown-linux-gnu",
			isNightly: true,
			hasRustSrc: true,
			baseEnv: {},
		}),
		[
			"cargo",
			"build",
			"--release",
			"--target",
			"aarch64-linux-android",
			"-p",
			"risuko-cli",
			"-Z",
			"build-std=std,panic_abort",
			"-Z",
			"build-std-features=optimize_for_size",
		],
	);

	const fastArgs = [
		"cargo",
		"build",
		"--profile",
		"release-fast",
		"--target",
		"aarch64-linux-android",
		"-p",
		"risuko-cli",
	];
	assert.deepEqual(
		prepareAndroidCommandArgs({
			args: fastArgs,
			host: "x86_64-unknown-linux-gnu",
			isNightly: true,
			hasRustSrc: true,
			baseEnv: {},
		}),
		fastArgs,
	);

	const gradleArgs = [
		"./android/gradlew",
		"-p",
		"android",
		":app:assembleArm64Release",
	];
	assert.deepEqual(
		prepareAndroidCommandArgs({
			args: gradleArgs,
			host: "x86_64-unknown-linux-gnu",
			isNightly: true,
			hasRustSrc: true,
			baseEnv: {},
		}),
		gradleArgs,
	);
});
