#!/usr/bin/env node
import { copyFileSync, existsSync, mkdirSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { ROOT } from "./lib/repo.mjs";
import { capture, handOver, isMain, which } from "./lib/run.mjs";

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

const BUILD_STD = [
	"-Z",
	"build-std=std,panic_abort",
	"-Z",
	"build-std-features=optimize_for_size",
];

const SINGLE_SETTINGS =
	/^(threads|force-unwind-tables|merge-functions|fmt-debug|location-detail|link-arg=-fuse-ld)=/;

function cargoOptions(argv) {
	const end = argv.indexOf("--");
	return end < 0 ? argv : argv.slice(0, end);
}

function optionValues(argv, name) {
	const options = cargoOptions(argv);
	return options.flatMap((arg, index) => {
		if (arg.startsWith(`${name}=`)) {
			return [arg.slice(name.length + 1)];
		}
		return arg === name && options[index + 1] ? [options[index + 1]] : [];
	});
}

export function cargoProfile(argv) {
	if (cargoOptions(argv).includes("--release")) {
		return "release";
	}
	return optionValues(argv, "--profile")[0] ?? "dev";
}

export function cargoTargets(argv) {
	return optionValues(argv, "--target").map((triple) =>
		triple.replace(/\.\d+(\.\d+)*$/, ""),
	);
}

export function targetEnvKey(triple) {
	return triple.toUpperCase().replace(/[^A-Z0-9]/g, "_");
}

export function detectToolchain(read = (args) => capture("rustc", args)) {
	const verbose = read(["-vV"]);
	const sysroot = read(["--print", "sysroot"]);
	const minor = verbose.match(/^release:\s*1\.(\d+)\./m)?.[1];
	return {
		host: verbose.match(/^host:\s*(\S+)/m)?.[1] ?? "",
		isNightly: /nightly/i.test(verbose),
		sysroot,
		hasRustSrc:
			sysroot !== "" &&
			existsSync(
				join(sysroot, "lib", "rustlib", "src", "rust", "library", "Cargo.toml"),
			),
		// Older cargo rejects the trim-paths profile setting instead of ignoring it
		canTrimPaths: Number(minor) >= 101,
	};
}

export function detectSccache({
	env = process.env,
	platform = process.platform,
	find = (command) => which(command, env, platform),
	readVersion = (bin) => capture(bin, ["--version"], env),
} = {}) {
	if (env.RISUKO_NO_SCCACHE === "1" || env.RUSTC_WRAPPER) {
		return "";
	}
	const bin = find("sccache");
	if (bin && platform === "win32") {
		const [major, minor] =
			readVersion(bin)
				.match(/(\d+)\.(\d+)\.\d+/)
				?.slice(1) ?? [];
		if (!(Number(major) > 0 || Number(minor) >= 20)) {
			console.warn(
				"[Risuko] Skipping local sccache on Windows (upgrade to sccache >= 0.20.0 to avoid OS error 206)",
			);
			return "";
		}
	}
	return bin;
}

export function sccacheEnv(bin, env = process.env) {
	if (!bin) {
		return {};
	}
	return {
		RUSTC_WRAPPER: bin,
		SCCACHE_ALLOW_INCREMENTAL: env.SCCACHE_ALLOW_INCREMENTAL || "1",
		SCCACHE_DIRECT: env.SCCACHE_DIRECT || "true",
		SCCACHE_BASEDIRS: env.SCCACHE_BASEDIRS || ROOT,
	};
}

export function detectFastLinker({
	platform = process.platform,
	target,
	host = "",
	sysroot = "",
	find = (command) => which(command, process.env, platform),
	fileExists = existsSync,
}) {
	const bin = sysroot && host && join(sysroot, "lib", "rustlib", host, "bin");
	if (platform === "linux" && target.includes("unknown-linux-gnu")) {
		if (find("clang") && find("mold")) {
			return { linker: "clang", flags: ["-C", "link-arg=-fuse-ld=mold"] };
		}
		const bundled = bin && join(bin, "gcc-ld");
		if (bundled && !/\s/.test(bundled) && fileExists(join(bundled, "ld.lld"))) {
			return {
				linker: "",
				flags: ["-C", `link-arg=-B${bundled}`, "-C", "link-arg=-fuse-ld=lld"],
			};
		}
		if (find("lld") || find("ld.lld")) {
			return { linker: "", flags: ["-C", "link-arg=-fuse-ld=lld"] };
		}
	}
	if (platform === "win32" && target.includes("pc-windows-msvc")) {
		const llvm = "C:\\Program Files\\LLVM\\bin\\lld-link.exe";
		const linker =
			[bin && join(bin, "rust-lld.exe")].find(
				(path) => path && fileExists(path),
			) ||
			find("lld-link") ||
			(fileExists(llvm) ? llvm : "");
		return linker ? { linker, flags: [] } : null;
	}
	return null;
}

export function sizeFlags(target, { isNightly, canDropSections }) {
	const flags = [];
	if (!target.includes("windows")) {
		flags.push("-C", "force-unwind-tables=no");
		if (!target.startsWith("i686-")) {
			flags.push("-C", "llvm-args=-enable-machine-outliner=always");
		}
	}
	if (isNightly) {
		flags.push(
			"-Z",
			"merge-functions=aliases",
			"-Z",
			"fmt-debug=shallow",
			"-Z",
			"location-detail=none",
		);
	}
	if (target.includes("apple-darwin")) {
		flags.push("-C", "link-arg=-Wl,-dead_strip");
	} else if (canDropSections) {
		flags.push(
			"-C",
			"link-arg=-Wl,--gc-sections",
			"-C",
			"link-arg=-Wl,--icf=all",
		);
	}
	return flags;
}

// A flag the caller already set wins over ours, whatever its value
export function mergeRustflags(existing, extra) {
	const merged = String(existing ?? "")
		.split(/\s+/)
		.filter(Boolean);
	const settingOf = (value) => value.match(SINGLE_SETTINGS)?.[0];
	for (let i = 0; i + 1 < extra.length; i += 2) {
		const [flag, value] = [extra[i], extra[i + 1]];
		const setting = settingOf(value);
		const isSet = merged.some(
			(part) => part === value || (setting && settingOf(part) === setting),
		);
		if (!isSet) {
			merged.push(flag, value);
		}
	}
	return merged.join(" ");
}

export function withBuildStd(argv, toolchain, env = process.env) {
	const isWanted =
		argv[0] === "cargo" &&
		["build", "zigbuild"].includes(argv[1]) &&
		cargoProfile(argv) === "release" &&
		toolchain.isNightly &&
		toolchain.hasRustSrc &&
		env.RISUKO_NO_BUILD_STD !== "1";
	if (!isWanted) {
		return { argv, injectedTarget: "" };
	}
	const head = [...cargoOptions(argv)];
	const injectedTarget = cargoTargets(head).length ? "" : toolchain.host;
	if (injectedTarget) {
		head.push("--target", injectedTarget);
	}
	if (!head.some((arg) => arg.startsWith("build-std="))) {
		head.push(...BUILD_STD);
	}
	return {
		argv: [...head, ...argv.slice(cargoOptions(argv).length)],
		injectedTarget,
	};
}

export function buildCargoEnv({
	argv,
	toolchain,
	baseEnv = process.env,
	cwd = process.cwd(),
	platform = process.platform,
	sccache = "",
	findLinker = detectFastLinker,
}) {
	const env = { ...baseEnv };
	if (env.CARGO_TARGET_DIR?.trim()) {
		env.CARGO_TARGET_DIR = resolve(cwd, env.CARGO_TARGET_DIR.trim());
	} else {
		delete env.CARGO_TARGET_DIR;
	}
	if (!env.RUSTC_WRAPPER && env.RISUKO_NO_SCCACHE !== "1") {
		Object.assign(env, sccacheEnv(sccache, baseEnv));
	}

	const { host, isNightly, sysroot, canTrimPaths } = toolchain;
	const profile = cargoProfile(argv);
	const isRelease = profile === "release" || profile === "release-fast";
	const isSmall = isRelease && env.RISUKO_NO_SIZE_FLAGS !== "1";
	// Trimmed paths tie sccache entries to one target dir, so release-fast keeps them
	if (canTrimPaths && profile === "release") {
		env.CARGO_PROFILE_RELEASE_TRIM_PATHS ||= "all";
	}
	if (isSmall) {
		env.LIBSQLITE3_FLAGS ||= SQLITE_TRIM_FLAGS;
	}
	const hasGlobalFlags = Boolean(
		env.RUSTFLAGS?.trim() || env.CARGO_ENCODED_RUSTFLAGS?.trim(),
	);
	// cargo-zigbuild brings its own linker
	const canPickLinker =
		argv[1] !== "zigbuild" && env.RISUKO_NO_FAST_LINKER !== "1";
	const targets = cargoTargets(argv);
	for (const target of targets.length ? targets : [host].filter(Boolean)) {
		const key = `CARGO_TARGET_${targetEnvKey(target)}`;
		const flags = [];
		if (isNightly && env.RISUKO_NO_PARALLEL_FRONTEND !== "1") {
			flags.push("-Z", "threads=0");
		}
		if (canPickLinker && !env[`${key}_LINKER`]) {
			const fast = findLinker({ platform, target, host, sysroot });
			if (fast?.linker) {
				env[`${key}_LINKER`] = fast.linker;
			}
			flags.push(...(fast?.flags ?? []));
		}
		if (isRelease && target.endsWith("-windows-msvc")) {
			flags.push("-C", "target-feature=+crt-static");
		}
		if (isSmall) {
			const hasOwnLinker = flags.some((flag) => flag.includes("-fuse-ld="));
			const canDropSections =
				target.includes("linux-android") ||
				(target.includes("unknown-linux-gnu") && hasOwnLinker);
			flags.push(...sizeFlags(target, { isNightly, canDropSections }));
		}
		if (flags.length && !hasGlobalFlags) {
			env[`${key}_RUSTFLAGS`] = mergeRustflags(env[`${key}_RUSTFLAGS`], flags);
		}
	}
	return env;
}

// build-std needs --target, which moves the binary; copy it where it is expected
function copyHostBinary(argv, env, target) {
	const manifest = optionValues(argv, "--manifest-path")[0];
	const targetDir =
		env.CARGO_TARGET_DIR ??
		(manifest
			? join(dirname(resolve(manifest)), "target")
			: join(ROOT, "crates", "target"));
	const name = process.platform === "win32" ? "risuko.exe" : "risuko";
	const built = join(targetDir, target, "release", name);
	if (existsSync(built)) {
		mkdirSync(join(targetDir, "release"), { recursive: true });
		copyFileSync(built, join(targetDir, "release", name));
	}
}

function main(args) {
	if (args.length === 0) {
		console.error("Usage: node scripts/cargo-env.mjs <command> [args...]");
		process.exit(2);
	}
	const toolchain = detectToolchain();
	const { argv, injectedTarget } = withBuildStd(args, toolchain);
	const env = buildCargoEnv({ argv, toolchain, sccache: detectSccache() });
	handOver(argv[0], argv.slice(1), env, () => {
		if (injectedTarget) {
			copyHostBinary(argv, env, injectedTarget);
		}
	});
}

if (isMain(import.meta)) {
	main(process.argv.slice(2));
}
