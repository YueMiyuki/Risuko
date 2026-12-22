#!/usr/bin/env node
import { spawn, spawnSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync } from "node:fs";
import { delimiter, dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { canonicalizeCargoTargetDir } from "./android-jni-libs.mjs";

const projectRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");

const SQLITE_TRIM_FLAGS = [
	"-USQLITE_ENABLE_FTS3",
	"-USQLITE_ENABLE_FTS3_PARENTHESIS",
	"-USQLITE_ENABLE_FTS5",
	"-USQLITE_ENABLE_RTREE",
	"-USQLITE_ENABLE_DBSTAT_VTAB",
	"-USQLITE_ENABLE_STAT4",
	"-USQLITE_SOUNDEX",
	"-USQLITE_ENABLE_COLUMN_METADATA",
	"-USQLITE_ENABLE_LOAD_EXTENSION",
	"-DSQLITE_OMIT_LOAD_EXTENSION",
].join(" ");

export function targetTripleToEnvKey(triple) {
	return String(triple ?? "")
		.trim()
		.toUpperCase()
		.replace(/[^A-Z0-9]/g, "_");
}

export function parseTargetsFromArgs(argv) {
	const targets = [];
	for (let i = 0; i < argv.length; i += 1) {
		const arg = argv[i];
		if (arg === "--") {
			break;
		}
		if (arg === "--target" && argv[i + 1]) {
			targets.push(argv[i + 1]);
			i += 1;
		} else if (arg.startsWith("--target=")) {
			const val = arg.slice("--target=".length).trim();
			if (val) {
				targets.push(val);
			}
		}
	}
	return targets;
}

export function isStrictReleaseCargoArgs(argv) {
	for (let i = 0; i < argv.length; i += 1) {
		const arg = argv[i];
		if (arg === "--") {
			break;
		}
		if (arg === "--release") {
			return true;
		}
		if (arg === "--profile" && argv[i + 1]) {
			if (argv[i + 1].trim() === "release") {
				return true;
			}
			i += 1;
		} else if (arg.startsWith("--profile=")) {
			if (arg.slice("--profile=".length).trim() === "release") {
				return true;
			}
		}
	}
	return false;
}

export function prepareCargoArgs({
	argv = [],
	host = "",
	isNightly = false,
	hasRustSrc = false,
	baseEnv = process.env,
} = {}) {
	if (
		argv[0] !== "cargo" ||
		argv[1] !== "build" ||
		!isStrictReleaseCargoArgs(argv) ||
		!isNightly ||
		!hasRustSrc ||
		baseEnv.RISUKO_NO_BUILD_STD === "1"
	) {
		return { argv: [...argv], injectedHostTarget: "" };
	}

	const sepIdx = argv.indexOf("--");
	const head = sepIdx >= 0 ? argv.slice(0, sepIdx) : [...argv];
	const tail = sepIdx >= 0 ? argv.slice(sepIdx) : [];

	let injectedHostTarget = "";
	if (parseTargetsFromArgs(head).length === 0 && host) {
		head.push("--target", host);
		injectedHostTarget = host;
	}
	if (!head.some((t) => t.startsWith("build-std="))) {
		head.push(
			"-Z",
			"build-std=std,panic_abort",
			"-Z",
			"build-std-features=optimize_for_size",
		);
	}
	return { argv: [...head, ...tail], injectedHostTarget };
}

export function isReleaseCargoArgs(argv) {
	for (let i = 0; i < argv.length; i += 1) {
		const arg = argv[i];
		if (arg === "--") {
			break;
		}
		if (arg === "--release") {
			return true;
		}
		if (arg === "--profile" && argv[i + 1]) {
			const profile = argv[i + 1].trim();
			if (profile === "release" || profile === "release-fast") {
				return true;
			}
			i += 1;
		} else if (arg.startsWith("--profile=")) {
			const profile = arg.slice("--profile=".length).trim();
			if (profile === "release" || profile === "release-fast") {
				return true;
			}
		}
	}
	return false;
}

export function parseSccacheVersion(text) {
	const match = String(text ?? "").match(/(\d+)\.(\d+)\.(\d+)/);
	if (!match) {
		return null;
	}
	return [Number(match[1]), Number(match[2]), Number(match[3])];
}

export function isWindowsSafeSccacheVersion(version) {
	if (!version) {
		return false;
	}
	const [major, minor] = version;
	return major > 0 || minor >= 20;
}

function defaultWhich(cmd, env = process.env, platform = process.platform) {
	if (platform === "win32") {
		const result = spawnSync("where.exe", [cmd], { encoding: "utf8", env });
		const first = result.stdout?.trim().split(/\r?\n/)[0];
		if (result.status === 0 && first) {
			return first;
		}
		const exe = cmd.endsWith(".exe") ? cmd : `${cmd}.exe`;
		for (const dir of (env.PATH || "").split(delimiter)) {
			if (!dir) {
				continue;
			}
			const candidate = join(dir, exe);
			if (existsSync(candidate)) {
				return candidate;
			}
		}
		return "";
	}
	const result = spawnSync("which", [cmd], { encoding: "utf8", env });
	const found = result.stdout?.trim();
	return result.status === 0 && found ? found : "";
}

function defaultReadCommand(cmd, args, env = process.env) {
	const result = spawnSync(cmd, args, { encoding: "utf8", env });
	if (result.status !== 0) {
		return "";
	}
	return result.stdout?.trim() ?? "";
}

export function detectSccache({
	env = process.env,
	platform = process.platform,
	which = (cmd) => defaultWhich(cmd, env, platform),
	readVersion = (bin) => defaultReadCommand(bin, ["--version"], env),
} = {}) {
	if (env.RISUKO_NO_SCCACHE === "1" || env.RUSTC_WRAPPER) {
		return "";
	}
	const bin = which("sccache");
	if (!bin) {
		return "";
	}
	if (platform === "win32") {
		const version = parseSccacheVersion(readVersion(bin));
		if (!isWindowsSafeSccacheVersion(version)) {
			console.warn(
				"[Risuko] Skipping local sccache on Windows (upgrade to sccache >= 0.20.0 to avoid OS error 206)",
			);
			return "";
		}
	}
	return bin;
}

export function detectRustcInfo({
	env = process.env,
	readCommand = (cmd, args) => defaultReadCommand(cmd, args, env),
} = {}) {
	const verbose = readCommand("rustc", ["-vV"]);
	const hostMatch = verbose.match(/^host:\s*(\S+)/m);
	const host = hostMatch?.[1] ?? "";
	const isNightly = /nightly/i.test(verbose);
	const sysroot = readCommand("rustc", ["--print", "sysroot"]);
	// Older cargo rejects the trim-paths profile setting instead of ignoring it
	const minor = verbose.match(/^release:\s*1\.(\d+)\./m)?.[1];
	const canTrimPaths = Number(minor) >= 101;
	return { host, isNightly, sysroot, canTrimPaths };
}

export function detectFastLinker({
	platform = process.platform,
	target = "",
	host = "",
	sysroot = "",
	which = (cmd) => defaultWhich(cmd, process.env, platform),
	fileExists = existsSync,
} = {}) {
	if (!target) {
		return null;
	}
	if (platform === "linux" && target.includes("unknown-linux-gnu")) {
		if (which("clang") && which("mold")) {
			return { linker: "clang", flags: ["-C", "link-arg=-fuse-ld=mold"] };
		}
		if (which("lld") || which("ld.lld")) {
			return { linker: "", flags: ["-C", "link-arg=-fuse-ld=lld"] };
		}
		if (sysroot && host) {
			const gccLdDir = join(sysroot, "lib", "rustlib", host, "bin", "gcc-ld");
			if (!/\s/.test(gccLdDir) && fileExists(join(gccLdDir, "ld.lld"))) {
				return {
					linker: "",
					flags: [
						"-C",
						`link-arg=-B${gccLdDir}`,
						"-C",
						"link-arg=-fuse-ld=lld",
					],
				};
			}
		}
		return null;
	}
	if (platform === "win32" && target.includes("pc-windows-msvc")) {
		const onPath = which("lld-link");
		if (onPath) {
			return { linker: onPath, flags: [] };
		}
		if (sysroot && host) {
			const bundled = join(
				sysroot,
				"lib",
				"rustlib",
				host,
				"bin",
				"rust-lld.exe",
			);
			if (fileExists(bundled)) {
				return { linker: bundled, flags: [] };
			}
		}
		const llvmDefault = "C:\\Program Files\\LLVM\\bin\\lld-link.exe";
		if (fileExists(llvmDefault)) {
			return { linker: llvmDefault, flags: [] };
		}
		return null;
	}
	return null;
}

export function mergeRustflags(existing, extraFlags) {
	const parts = String(existing ?? "")
		.trim()
		.split(/\s+/)
		.filter(Boolean);
	for (let i = 0; i < extraFlags.length; i += 1) {
		const token = extraFlags[i];
		if ((token === "-C" || token === "-Z") && extraFlags[i + 1]) {
			const pair = `${token} ${extraFlags[i + 1]}`;
			const prefix = extraFlags[i + 1].split("=")[0];
			const hasConflict =
				parts.join(" ").includes(pair) ||
				(prefix === "threads" && parts.some((p) => p.startsWith("threads="))) ||
				(prefix === "force-unwind-tables" &&
					parts.some((p) => p.startsWith("force-unwind-tables="))) ||
				(prefix === "merge-functions" &&
					parts.some((p) => p.startsWith("merge-functions="))) ||
				(prefix === "fmt-debug" &&
					parts.some((p) => p.startsWith("fmt-debug="))) ||
				(prefix === "location-detail" &&
					parts.some((p) => p.startsWith("location-detail="))) ||
				(extraFlags[i + 1].includes("-fuse-ld=") &&
					parts.some((p) => p.includes("-fuse-ld=")));
			if (!hasConflict) {
				parts.push(token, extraFlags[i + 1]);
			}
			i += 1;
		} else if (!parts.includes(token)) {
			parts.push(token);
		}
	}
	return parts.join(" ");
}

export function buildCargoEnv({
	baseEnv = process.env,
	argv = [],
	cwd = process.cwd(),
	basedirs = projectRoot,
	platform = process.platform,
	host = "",
	isNightly = false,
	sysroot = "",
	sccachePath = "",
	linkerResolver = detectFastLinker,
	canTrimPaths = false,
} = {}) {
	const env = canonicalizeCargoTargetDir(baseEnv, cwd);

	if (sccachePath && !env.RUSTC_WRAPPER && env.RISUKO_NO_SCCACHE !== "1") {
		env.RUSTC_WRAPPER = sccachePath;
		if (!env.SCCACHE_ALLOW_INCREMENTAL) {
			env.SCCACHE_ALLOW_INCREMENTAL = "1";
		}
		if (!env.SCCACHE_DIRECT) {
			env.SCCACHE_DIRECT = "true";
		}
		if (!env.SCCACHE_BASEDIRS && basedirs) {
			env.SCCACHE_BASEDIRS = basedirs;
		}
	}

	const targets = parseTargetsFromArgs(argv);
	const effectiveTargets = targets.length > 0 ? targets : host ? [host] : [];
	const hasGlobalRustflags = Boolean(
		env.RUSTFLAGS?.trim() || env.CARGO_ENCODED_RUSTFLAGS?.trim(),
	);
	const releaseBuild = isReleaseCargoArgs(argv);

	// Trimmed paths tie sccache entries to one target dir, so release-fast keeps them
	if (canTrimPaths && isStrictReleaseCargoArgs(argv)) {
		env.CARGO_PROFILE_RELEASE_TRIM_PATHS ||= "all";
	}
	if (releaseBuild && env.RISUKO_NO_SIZE_FLAGS !== "1") {
		env.LIBSQLITE3_FLAGS ||= SQLITE_TRIM_FLAGS;
	}

	for (const target of effectiveTargets) {
		const envKey = targetTripleToEnvKey(target);
		if (!envKey) {
			continue;
		}
		const extraFlags = [];

		if (isNightly && env.RISUKO_NO_PARALLEL_FRONTEND !== "1") {
			extraFlags.push("-Z", "threads=0");
		}

		const linkerVar = `CARGO_TARGET_${envKey}_LINKER`;
		if (env.RISUKO_NO_FAST_LINKER !== "1" && !env[linkerVar]) {
			const fastLinker = linkerResolver({ platform, target, host, sysroot });
			if (fastLinker?.linker) {
				env[linkerVar] = fastLinker.linker;
			}
			if (fastLinker?.flags?.length) {
				extraFlags.push(...fastLinker.flags);
			}
		}

		if (releaseBuild && target.endsWith("-windows-msvc")) {
			extraFlags.push("-C", "target-feature=+crt-static");
		}

		if (releaseBuild && env.RISUKO_NO_SIZE_FLAGS !== "1") {
			if (!target.includes("windows")) {
				extraFlags.push("-C", "force-unwind-tables=no");
				if (!target.startsWith("i686-")) {
					extraFlags.push("-C", "llvm-args=-enable-machine-outliner=always");
				}
			}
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
			if (target.includes("apple-darwin")) {
				extraFlags.push("-C", "link-arg=-Wl,-dead_strip");
			} else if (
				target.includes("linux-android") ||
				(target.includes("unknown-linux-gnu") &&
					extraFlags.some((f) => f.includes("-fuse-ld=")))
			) {
				extraFlags.push(
					"-C",
					"link-arg=-Wl,--gc-sections",
					"-C",
					"link-arg=-Wl,--icf=all",
				);
			}
		}

		if (!hasGlobalRustflags && extraFlags.length > 0) {
			const flagsVar = `CARGO_TARGET_${envKey}_RUSTFLAGS`;
			env[flagsVar] = mergeRustflags(env[flagsVar], extraFlags);
		}
	}

	return env;
}

function resolveTargetDirFromArgs(argv, env) {
	if (env.CARGO_TARGET_DIR?.trim()) {
		return resolve(env.CARGO_TARGET_DIR.trim());
	}
	for (let i = 0; i < argv.length; i += 1) {
		const arg = argv[i];
		if (arg === "--") {
			break;
		}
		if (arg === "--manifest-path" && argv[i + 1]) {
			return join(dirname(resolve(argv[i + 1])), "target");
		}
		if (arg.startsWith("--manifest-path=")) {
			return join(
				dirname(resolve(arg.slice("--manifest-path=".length))),
				"target",
			);
		}
	}
	return join(projectRoot, "crates", "target");
}

function main() {
	const args = process.argv.slice(2);
	const { host, isNightly, sysroot, canTrimPaths } = detectRustcInfo();
	const hasRustSrc = Boolean(
		sysroot &&
			existsSync(
				join(sysroot, "lib", "rustlib", "src", "rust", "library", "Cargo.toml"),
			),
	);
	const prepared = prepareCargoArgs({
		argv: args,
		host,
		isNightly,
		hasRustSrc,
		baseEnv: process.env,
	});
	const sccachePath = detectSccache();
	const env = buildCargoEnv({
		baseEnv: process.env,
		argv: prepared.argv,
		host,
		isNightly,
		sysroot,
		sccachePath,
		canTrimPaths,
	});

	if (args.length === 0) {
		console.log(`HOST=${host}`);
		console.log(`NIGHTLY=${isNightly}`);
		if (env.RUSTC_WRAPPER) {
			console.log("RUSTC_WRAPPER is set");
		}
		const hostKey = targetTripleToEnvKey(host);
		if (env[`CARGO_TARGET_${hostKey}_LINKER`]) {
			console.log(`CARGO_TARGET_${hostKey}_LINKER is set`);
		}
		if (env[`CARGO_TARGET_${hostKey}_RUSTFLAGS`]) {
			console.log(`CARGO_TARGET_${hostKey}_RUSTFLAGS is set`);
		}
		process.exit(0);
	}

	const child = spawn(prepared.argv[0], prepared.argv.slice(1), {
		stdio: "inherit",
		env,
		shell:
			process.platform === "win32" && /\.(cmd|bat)$/i.test(prepared.argv[0]),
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
		if (code === 0 && prepared.injectedHostTarget) {
			const targetDir = resolveTargetDirFromArgs(prepared.argv, env);
			const exeName = process.platform === "win32" ? "risuko.exe" : "risuko";
			const srcBin = join(
				targetDir,
				prepared.injectedHostTarget,
				"release",
				exeName,
			);
			if (existsSync(srcBin)) {
				const dstDir = join(targetDir, "release");
				mkdirSync(dstDir, { recursive: true });
				copyFileSync(srcBin, join(dstDir, exeName));
			}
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
