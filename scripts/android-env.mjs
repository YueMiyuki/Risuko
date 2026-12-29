#!/usr/bin/env node
import { existsSync } from "node:fs";
import { delimiter, join, resolve } from "node:path";
import {
	cargoProfile,
	detectSccache,
	detectToolchain,
	mergeRustflags,
	sccacheEnv,
	sizeFlags,
	targetEnvKey,
	withBuildStd,
} from "./cargo-env.mjs";
import { ROOT } from "./lib/repo.mjs";
import { handOver, isMain, run } from "./lib/run.mjs";

const NDK_VERSION = "27.2.12479018";

const TARGETS = {
	"armv7-linux-androideabi": { clang: "armv7a-linux-androideabi" },
	"aarch64-linux-android": {
		clang: "aarch64-linux-android",
		has16kPages: true,
	},
	"i686-linux-android": { clang: "i686-linux-android" },
	"x86_64-linux-android": { clang: "x86_64-linux-android", has16kPages: true },
};

export function resolveNdkHome(env, sdkRoot, exists = existsSync) {
	const version = env.ANDROID_NDK_VERSION;
	const pinned = join(sdkRoot, "ndk", version || NDK_VERSION);
	// CI images set ANDROID_NDK_HOME to another release than the one asked for
	if (version && exists(pinned)) {
		return pinned;
	}
	return env.ANDROID_NDK_HOME || pinned;
}

export function isDebugInvocation(args, prebuildProfile) {
	if (prebuildProfile === "debug") {
		return true;
	}
	if (args[0] === "cargo") {
		return !cargoProfile(args).startsWith("release");
	}
	return args.some((arg) => /Debug/i.test(arg));
}

export function androidTargetEnv({
	llvmBin,
	api = "24",
	platform = process.platform,
	isNightly = false,
	isDebug = false,
	baseEnv = process.env,
}) {
	const script = platform === "win32" ? ".cmd" : "";
	const exe = platform === "win32" ? ".exe" : "";
	const env = {};
	for (const [triple, { clang, has16kPages }] of Object.entries(TARGETS)) {
		const ccKey = triple.replaceAll("-", "_");
		const key = `CARGO_TARGET_${targetEnvKey(triple)}`;
		const cc = join(llvmBin, `${clang}${api}-clang${script}`);
		env[`CC_${ccKey}`] = cc;
		env[`CXX_${ccKey}`] = join(llvmBin, `${clang}${api}-clang++${script}`);
		env[`AR_${ccKey}`] = join(llvmBin, `llvm-ar${exe}`);
		env[`RANLIB_${ccKey}`] = join(llvmBin, `llvm-ranlib${exe}`);
		env[`${key}_LINKER`] = cc;

		const flags = [];
		if (has16kPages) {
			flags.push("-C", "link-arg=-Wl,-z,max-page-size=16384");
		}
		if (isNightly && baseEnv.RISUKO_NO_PARALLEL_FRONTEND !== "1") {
			flags.push("-Z", "threads=0");
		}
		if (!isDebug && baseEnv.RISUKO_NO_SIZE_FLAGS !== "1") {
			flags.push(...sizeFlags(triple, { isNightly, canDropSections: true }));
		}
		if (flags.length) {
			env[`${key}_RUSTFLAGS`] = mergeRustflags(
				baseEnv[`${key}_RUSTFLAGS`],
				flags,
			);
		}
	}
	return env;
}

function findLlvmBin(ndkHome) {
	const prebuilt = join(ndkHome, "toolchains", "llvm", "prebuilt");
	const own = {
		darwin: ["darwin-arm64", "darwin-x86_64"],
		linux: ["linux-x86_64"],
		win32: ["windows-x86_64"],
	}[process.platform];
	const bin = (own ?? [])
		.map((host) => join(prebuilt, host, "bin"))
		.find((dir) => existsSync(dir));
	if (!bin) {
		throw new Error(`Android NDK LLVM toolchain not found under: ${prebuilt}`);
	}
	return bin;
}

function findJavaHome(env) {
	const java = process.platform === "win32" ? "java.exe" : "java";
	return [
		env.ANDROID_JAVA_HOME,
		"/opt/homebrew/opt/openjdk@17/libexec/openjdk.jdk/Contents/Home",
		"/opt/homebrew/opt/openjdk@21/libexec/openjdk.jdk/Contents/Home",
		env.JAVA_HOME,
	].find((home) => home && existsSync(join(home, "bin", java)));
}

export function parseArgs(argv) {
	const options = { targets: [], profile: "release", command: [] };
	for (let i = 0; i < argv.length; i += 1) {
		if (argv[i] === "--cargo-targets" && argv[i + 1]) {
			const list = argv[++i];
			options.targets =
				list === "all" ? Object.keys(TARGETS) : list.split(",").filter(Boolean);
		} else if (argv[i] === "--cargo-profile" && argv[i + 1]) {
			options.profile = argv[++i];
		} else {
			options.command.push(argv[i]);
		}
	}
	return options;
}

function prebuildArgs(profile, targets) {
	const args = ["cargo", "build", "--manifest-path"];
	args.push(join(ROOT, "crates", "Cargo.toml"), "--locked", "-p");
	args.push("risuko-mobile");
	if (profile === "release") {
		args.push("--release");
	} else if (profile !== "debug") {
		args.push("--profile", profile);
	}
	return args.concat(targets.flatMap((triple) => ["--target", triple]));
}

function main(argv) {
	const { targets, profile, command } = parseArgs(argv);
	if (command.length === 0 && targets.length === 0) {
		console.error(
			"Usage: node scripts/android-env.mjs [--cargo-targets all|<triples>] [--cargo-profile <name>] [command] [args...]",
		);
		process.exit(2);
	}
	const env = { ...process.env };
	const sdkRoot =
		env.ANDROID_HOME ||
		env.ANDROID_SDK_ROOT ||
		"/opt/homebrew/share/android-commandlinetools";
	const ndkHome = resolveNdkHome(env, sdkRoot);
	const llvmBin = findLlvmBin(ndkHome);
	const javaHome = findJavaHome(env);
	const sccache = detectSccache();
	if (!sccache && !env.RUSTC_WRAPPER && env.RISUKO_NO_SCCACHE !== "1") {
		console.warn(
			"[Risuko] sccache not found; install sccache and add it to PATH to speed up Rust rebuilds",
		);
	}
	const toolchain = detectToolchain();
	const isFast =
		profile === "release-fast" ||
		command.some((arg) => arg.includes("release-fast"));
	if (toolchain.canTrimPaths && !isFast) {
		env.CARGO_PROFILE_RELEASE_TRIM_PATHS ||= "all";
	}
	if (env.CARGO_TARGET_DIR?.trim()) {
		env.CARGO_TARGET_DIR = resolve(env.CARGO_TARGET_DIR.trim());
	} else {
		delete env.CARGO_TARGET_DIR;
	}
	Object.assign(
		env,
		sccacheEnv(sccache, process.env),
		{
			ANDROID_HOME: sdkRoot,
			ANDROID_SDK_ROOT: sdkRoot,
			ANDROID_NDK_HOME: ndkHome,
			NDK_HOME: ndkHome,
			// Not env.PATH: a copy of process.env loses Windows' case-insensitive Path
			PATH: [javaHome && join(javaHome, "bin"), llvmBin, process.env.PATH]
				.filter(Boolean)
				.join(delimiter),
		},
		javaHome ? { JAVA_HOME: javaHome } : {},
		androidTargetEnv({
			llvmBin,
			api: env.ANDROID_API_LEVEL || "24",
			isNightly: toolchain.isNightly,
			isDebug: isDebugInvocation(command, profile),
		}),
	);

	if (targets.length) {
		const [cargo, ...args] = withBuildStd(
			prebuildArgs(profile, targets),
			toolchain,
			env,
		).argv;
		run(cargo, args, { env, cwd: ROOT });
	}

	if (command.length === 0) {
		return;
	}
	const [name, ...args] = withBuildStd(command, toolchain, env).argv;
	const isWrapper = /^(\.\/)?android\/gradlew$/.test(name);
	handOver(
		process.platform === "win32" && isWrapper
			? join(ROOT, "android", "gradlew.bat")
			: name,
		args,
		env,
	);
}

if (isMain(import.meta)) {
	main(process.argv.slice(2));
}
