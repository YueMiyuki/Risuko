#!/usr/bin/env node
import { execFileSync, spawnSync } from "node:child_process";
import { resolve } from "node:path";
import { ROOT } from "./lib/repo.mjs";
import { isMain } from "./lib/run.mjs";

const under =
	(...paths) =>
	(file) =>
		paths.some((path) =>
			path.endsWith("/") ? file.startsWith(path) : file === path,
		);

const script = (name) => [resolve(import.meta.dirname, name)];

export const CHECKS = [
	{
		name: "config keys",
		args: script("check-config-keys.mjs"),
		isNeededFor: under(
			"scripts/check-config-keys.mjs",
			"src/shared/configKeys.json",
			"src/shared/syncCategories.json",
			"crates/risuko-engine/src/config/defaults.rs",
		),
	},
	{
		name: "locales",
		args: script("check-locales.mjs"),
		isNeededFor: under("scripts/check-locales.mjs", "src/shared/locales/"),
	},
	{
		name: "invariants",
		args: script("check-repo-invariants.mjs"),
		isNeededFor: (file) =>
			/\.(rs|kts?|mjs|js)$/.test(file) ||
			under(
				"crates/Cargo.toml",
				"AGENTS.md",
				"README.md",
				"README-CN.md",
				".github/",
				"docs/",
			)(file),
	},
	{
		name: "rustfmt",
		args: [
			...script("cargo-env.mjs"),
			"cargo",
			"fmt",
			"--manifest-path",
			"crates/Cargo.toml",
			"--all",
			"--check",
		],
		isNeededFor: (file) => file.endsWith(".rs"),
	},
];

export function checksFor(staged) {
	return CHECKS.filter((check) => staged.some(check.isNeededFor));
}

export function splitStaged(staged, unstaged) {
	const partly = new Set(unstaged);
	return {
		restage: staged.filter((file) => !partly.has(file)),
		skipped: staged.filter((file) => partly.has(file)),
	};
}

function list(...args) {
	return execFileSync("git", [...args, "-z"], { encoding: "utf8" })
		.split("\0")
		.filter(Boolean);
}

function formatStaged(staged) {
	const { restage, skipped } = splitStaged(staged, list("diff", "--name-only"));
	execFileSync(
		"pnpm",
		[
			"exec",
			"biome",
			"check",
			"--write",
			"--staged",
			"--no-errors-on-unmatched",
			"--max-diagnostics",
			"none",
		],
		{ stdio: "inherit", shell: process.platform === "win32" },
	);
	if (restage.length > 0) {
		execFileSync("git", ["add", "--", ...restage], { stdio: "inherit" });
	}
	if (skipped.length > 0) {
		console.warn(
			`Formatted but not re-staged because only part of the file is staged: ${skipped.join(", ")}`,
		);
	}
}

function main() {
	const all = list("diff", "--cached", "--name-only", "--no-renames");
	const present = list("diff", "--cached", "--name-only", "--diff-filter=ACMR");
	if (present.length > 0) {
		formatStaged(present);
	}
	for (const { args } of checksFor(all)) {
		const { status } = spawnSync(process.execPath, args, {
			stdio: "inherit",
			cwd: ROOT,
		});
		if (status !== 0) {
			process.exitCode = status ?? 1;
		}
	}
}

if (isMain(import.meta)) {
	main();
}
