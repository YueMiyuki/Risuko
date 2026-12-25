#!/usr/bin/env node
import { spawn, spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { delimiter, dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { canonicalizeCargoTargetDir } from "./android-jni-libs.mjs";
import {
	detectRustcInfo,
	detectSccache,
	isReleaseCargoArgs,
	mergeRustflags,
	prepareCargoArgs,
	targetTripleToEnvKey,
} from "./cargo-env.mjs";

const projectRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");

const ANDROID_TARGETS = [
	{
		triple: "aarch64-linux-android",
		clangPrefix: "aarch64-linux-android",
		pageSize16k: true,
	},
	{
		triple: "armv7-linux-androideabi",
		clangPrefix: "armv7a-linux-androideabi",
		pageSize16k: false,
	},
	{
		triple: "i686-linux-android",
		clangPrefix: "i686-linux-android",
		pageSize16k: false,
	},
	{
		triple: "x86_64-linux-android",
		clangPrefix: "x86_64-linux-android",
		pageSize16k: true,
	},
];

export function isDebugAndroidInvocation({
	prebuildProfile = "release",
	args = [],
} = {}) {
	if (prebuildProfile === "debug") {
		return true;
	}
	if (args[0] === "cargo") {
		return !isReleaseCargoArgs(args);
	}
	return args.some((a) => /Debug/i.test(a));
}

export function buildAndroidTargetEnv({
	llvmBin,
	api = "24",
	platform = process.platform,
	isNightly = false,
	isDebugInvocation = false,
	baseEnv = process.env,
	canTrimPaths = false,
} = {}) {
	const clangExt = platform === "win32" ? ".cmd" : "";
	const exeExt = platform === "win32" ? ".exe" : "";
	const targetEnv = {};
	if (canTrimPaths) {
		targetEnv.CARGO_PROFILE_RELEASE_TRIM_PATHS =
			baseEnv.CARGO_PROFILE_RELEASE_TRIM_PATHS || "all";
	}

	for (const { triple, clangPrefix, pageSize16k } of ANDROID_TARGETS) {
		const ccKey = triple.replace(/-/g, "_");
		const envKey = targetTripleToEnvKey(triple);
		const cc = join(llvmBin, `${clangPrefix}${api}-clang${clangExt}`);
		const cxx = join(llvmBin, `${clangPrefix}${api}-clang++${clangExt}`);
		targetEnv[`CC_${ccKey}`] = cc;
		targetEnv[`CXX_${ccKey}`] = cxx;
		targetEnv[`AR_${ccKey}`] = join(llvmBin, `llvm-ar${exeExt}`);
		targetEnv[`RANLIB_${ccKey}`] = join(llvmBin, `llvm-ranlib${exeExt}`);
		targetEnv[`CARGO_TARGET_${envKey}_LINKER`] = cc;

		const extraFlags = [];
		if (pageSize16k) {
			extraFlags.push("-C", "link-arg=-Wl,-z,max-page-size=16384");
		}
		if (isNightly && baseEnv.RISUKO_NO_PARALLEL_FRONTEND !== "1") {
			extraFlags.push("-Z", "threads=0");
		}
		if (!isDebugInvocation && baseEnv.RISUKO_NO_SIZE_FLAGS !== "1") {
			extraFlags.push("-C", "force-unwind-tables=no");
			if (!triple.startsWith("i686-")) {
				extraFlags.push("-C", "llvm-args=-enable-machine-outliner=always");
			}
			extraFlags.push(
				"-C",
				"link-arg=-Wl,--gc-sections",
				"-C",
				"link-arg=-Wl,--icf=all",
			);
			if (isNightly) {
				extraFlags.push(
					"-Z",
					"merge-functions=aliases",
					"-Z",
					"fmt-debug=shallow",
					"-Z",
					"location-detail=none",
				);
			}
		}
		if (extraFlags.length > 0) {
			const flagsVar = `CARGO_TARGET_${envKey}_RUSTFLAGS`;
			targetEnv[flagsVar] = mergeRustflags(baseEnv[flagsVar], extraFlags);
		}
	}

	return targetEnv;
}

export function prepareAndroidCommandArgs({
	args = [],
	host = "",
	isNightly = false,
	hasRustSrc = false,
	baseEnv = process.env,
} = {}) {
	if (args[0] !== "cargo") {
		return [...args];
	}
	return prepareCargoArgs({
		argv: args,
		host,
		isNightly,
		hasRustSrc,
		baseEnv,
	}).argv;
}

function main() {
	const sdkRoot =
		process.env.ANDROID_HOME ||
		process.env.ANDROID_SDK_ROOT ||
		"/opt/homebrew/share/android-commandlinetools";
	const ndkVersion = process.env.ANDROID_NDK_VERSION || "27.2.12479018";
	const ndkHome =
		process.env.ANDROID_NDK_HOME || join(sdkRoot, "ndk", ndkVersion);
	const prebuiltRoot = join(ndkHome, "toolchains", "llvm", "prebuilt");
	const prebuiltHostCandidates = [
		process.platform === "darwin" && process.arch === "arm64"
			? "darwin-arm64"
			: "",
		process.platform === "darwin" ? "darwin-x86_64" : "",
		process.platform === "linux" ? "linux-x86_64" : "",
		process.platform === "win32" ? "windows-x86_64" : "",
		"darwin-arm64",
		"darwin-x86_64",
		"linux-x86_64",
		"windows-x86_64",
	].filter(Boolean);
	const prebuiltHost = prebuiltHostCandidates.find((host) =>
		existsSync(join(prebuiltRoot, host)),
	);
	if (!prebuiltHost) {
		console.error(
			`Android NDK prebuilt toolchain not found under: ${prebuiltRoot}`,
		);
		process.exit(1);
	}
	const llvmBin = join(prebuiltRoot, prebuiltHost, "bin");
	const api = process.env.ANDROID_API_LEVEL || "24";
	const javaExe = process.platform === "win32" ? "java.exe" : "java";
	const javaHomeCandidates = [
		process.env.ANDROID_JAVA_HOME,
		"/opt/homebrew/opt/openjdk@17/libexec/openjdk.jdk/Contents/Home",
		"/opt/homebrew/opt/openjdk@21/libexec/openjdk.jdk/Contents/Home",
		process.env.JAVA_HOME,
	].filter(Boolean);
	const javaHome = javaHomeCandidates.find((path) =>
		existsSync(join(path, "bin", javaExe)),
	);
	const javaBin = javaHome ? join(javaHome, "bin") : "";

	if (!existsSync(llvmBin)) {
		console.error(`Android NDK LLVM toolchain not found: ${llvmBin}`);
		process.exit(1);
	}

	const rawArgs = process.argv.slice(2);
	let prebuildTargets = [];
	let prebuildProfile = "release";
	const args = [];
	for (let i = 0; i < rawArgs.length; i += 1) {
		const arg = rawArgs[i];
		if (arg === "--cargo-targets" && rawArgs[i + 1]) {
			prebuildTargets = rawArgs[i + 1]
				.split(",")
				.map((t) => t.trim())
				.filter(Boolean);
			i += 1;
		} else if (arg === "--cargo-profile" && rawArgs[i + 1]) {
			prebuildProfile = rawArgs[i + 1].trim();
			i += 1;
		} else {
			args.push(arg);
		}
	}

	const sccache = detectSccache();
	if (
		!sccache &&
		!process.env.RUSTC_WRAPPER &&
		process.env.RISUKO_NO_SCCACHE !== "1"
	) {
		console.warn(
			"[Risuko] sccache not found; install sccache and add it to PATH to speed up Rust rebuilds",
		);
	}

	const isDebugInvocation = isDebugAndroidInvocation({
		prebuildProfile,
		args,
	});

	const { host, isNightly, sysroot, canTrimPaths } = detectRustcInfo();
	const hasRustSrc = Boolean(
		sysroot &&
			existsSync(
				join(sysroot, "lib", "rustlib", "src", "rust", "library", "Cargo.toml"),
			),
	);

	const targetEnv = buildAndroidTargetEnv({
		llvmBin,
		api,
		platform: process.platform,
		isNightly,
		isDebugInvocation,
		baseEnv: process.env,
		// Trimmed paths tie sccache entries to one target dir, so release-fast keeps them
		canTrimPaths:
			canTrimPaths &&
			prebuildProfile !== "release-fast" &&
			!args.some((a) => a.includes("release-fast")),
	});

	const env = canonicalizeCargoTargetDir({
		...process.env,
		...(sccache
			? {
					RUSTC_WRAPPER: sccache,
					SCCACHE_ALLOW_INCREMENTAL:
						process.env.SCCACHE_ALLOW_INCREMENTAL || "1",
					SCCACHE_DIRECT: process.env.SCCACHE_DIRECT || "true",
					SCCACHE_BASEDIRS: process.env.SCCACHE_BASEDIRS || projectRoot,
				}
			: {}),
		ANDROID_HOME: sdkRoot,
		ANDROID_SDK_ROOT: sdkRoot,
		ANDROID_NDK_HOME: ndkHome,
		NDK_HOME: ndkHome,
		...(javaHome ? { JAVA_HOME: javaHome } : {}),
		PATH: [javaBin, llvmBin, process.env.PATH || ""]
			.filter(Boolean)
			.join(delimiter),
		...targetEnv,
	});

	if (prebuildTargets.length > 0) {
		const cargoArgs = [
			"build",
			"--manifest-path",
			join(projectRoot, "crates", "Cargo.toml"),
			"--locked",
			"-p",
			"risuko-mobile",
		];
		if (prebuildProfile === "release") {
			cargoArgs.push("--release");
			if (isNightly && hasRustSrc && process.env.RISUKO_NO_BUILD_STD !== "1") {
				cargoArgs.push(
					"-Z",
					"build-std=std,panic_abort",
					"-Z",
					"build-std-features=optimize_for_size",
				);
			}
		} else if (prebuildProfile && prebuildProfile !== "debug") {
			cargoArgs.push("--profile", prebuildProfile);
		}
		for (const triple of prebuildTargets) {
			cargoArgs.push("--target", triple);
		}
		const cargoRes = spawnSync("cargo", cargoArgs, {
			stdio: "inherit",
			env,
			cwd: projectRoot,
		});
		if (cargoRes.error) {
			console.error(cargoRes.error.message);
			process.exit(1);
		}
		if (cargoRes.status !== 0) {
			process.exit(cargoRes.status ?? 1);
		}
	}

	if (args.length === 0) {
		console.log(`ANDROID_HOME=${env.ANDROID_HOME}`);
		console.log(`ANDROID_NDK_HOME=${env.ANDROID_NDK_HOME}`);
		if (env.JAVA_HOME) {
			console.log("JAVA_HOME is set");
		}
		if (env.RUSTC_WRAPPER) {
			console.log("RUSTC_WRAPPER is set");
		}
		console.log(`PATH prefix=${llvmBin}`);
		process.exit(0);
	}

	const commandArgs = prepareAndroidCommandArgs({
		args,
		host,
		isNightly,
		hasRustSrc,
		baseEnv: env,
	});

	let command = commandArgs[0];
	if (
		process.platform === "win32" &&
		(command === "./android/gradlew" || command === "android/gradlew")
	) {
		command = join(projectRoot, "android", "gradlew.bat");
	}

	const child = spawn(command, commandArgs.slice(1), {
		stdio: "inherit",
		env,
		shell: process.platform === "win32" && /\.(cmd|bat)$/i.test(command),
	});

	child.on("error", (err) => {
		console.error(err instanceof Error ? err.message : err);
		process.exit(1);
	});

	child.on("exit", (code, signal) => {
		if (signal) {
			process.kill(process.pid, signal);
			return;
		}
		process.exit(code ?? 1);
	});
}

if (
	process.argv[1] &&
	import.meta.url === pathToFileURL(resolve(process.argv[1])).href
) {
	main();
}
