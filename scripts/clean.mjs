#!/usr/bin/env node
import { existsSync, readdirSync, rmSync } from "node:fs";
import { join, relative } from "node:path";
import { cargoTargetDir, ROOT } from "./lib/repo.mjs";
import { isMain } from "./lib/run.mjs";

const TRIPLE = /^(aarch64|armv7|i686|x86_64)-/;
const GRADLE_DIRS = ["android/app/build", "android/build", "android/.gradle"];

export function cleanPaths(flags, root = ROOT, target = cargoTargetDir(root)) {
	const gradle = GRADLE_DIRS.map((dir) => join(root, dir));
	if (flags.has("--full")) {
		return [...gradle, target].filter(existsSync);
	}
	const triples = existsSync(target)
		? readdirSync(target).filter((name) => TRIPLE.test(name))
		: [];
	const isForeign = (name) =>
		/windows|linux-gnu/.test(name) ||
		(flags.has("--android") && name.includes("android"));
	const profiles = (dir) => [join(dir, "release"), join(dir, "release-fast")];
	return [
		...gradle,
		...profiles(target),
		...triples.flatMap((name) =>
			isForeign(name) ? [join(target, name)] : profiles(join(target, name)),
		),
		...(flags.has("--incremental")
			? [join(target, "debug", "incremental")]
			: []),
	].filter(existsSync);
}

if (isMain(import.meta)) {
	// pnpm passes its separator through
	const flags = new Set(process.argv.slice(2).filter((flag) => flag !== "--"));
	const known = ["--full", "--android", "--incremental", "--dry-run"];
	const unknown = [...flags].filter((flag) => !known.includes(flag));
	if (unknown.length) {
		console.error(
			`Unknown option: ${unknown.join(" ")}\nUsage: node scripts/clean.mjs [${known.join("] [")}]`,
		);
		process.exit(2);
	}
	const isDryRun = flags.has("--dry-run");
	for (const path of cleanPaths(flags)) {
		console.log(
			`${isDryRun ? "would remove" : "remove"} ${relative(ROOT, path)}`,
		);
		if (!isDryRun) {
			rmSync(path, { recursive: true, force: true });
		}
	}
	if (!flags.has("--full")) {
		console.log(
			"Kept target/debug; --incremental drops its incremental cache, --android the Android targets, --full everything",
		);
	}
}
