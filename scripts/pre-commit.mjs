#!/usr/bin/env node
import { execFileSync, spawnSync } from "node:child_process";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

const KEY_CHECK_SCRIPT = resolve(import.meta.dirname, "check-config-keys.mjs");
const LOCALE_CHECK_SCRIPT = resolve(import.meta.dirname, "check-locales.mjs");
const INVARIANT_CHECK_SCRIPT = resolve(
	import.meta.dirname,
	"check-repo-invariants.mjs",
);

const KEY_CHECK_INPUTS = new Set([
	"scripts/check-config-keys.mjs",
	"scripts/config-key-exceptions.json",
	"src/shared/configKeys.json",
	"src/shared/syncCategories.json",
	"crates/risuko-engine/src/config/defaults.rs",
]);

const LOCALE_CHECK_INPUTS = new Set([
	"scripts/check-locales.mjs",
	"scripts/locale-baseline.json",
]);

const INVARIANT_CHECK_INPUTS = new Set([
	"crates/Cargo.toml",
	"crates/risuko-core/src/i18n.rs",
	"scripts/check-repo-invariants.mjs",
	"AGENTS.md",
	"README.md",
	"README-CN.md",
]);

export function needsKeyCheck(staged) {
	return staged.some((file) => KEY_CHECK_INPUTS.has(file));
}

export function needsLocaleCheck(staged) {
	return staged.some(
		(file) =>
			LOCALE_CHECK_INPUTS.has(file) || file.startsWith("src/shared/locales/"),
	);
}

export function needsInvariantCheck(staged) {
	return staged.some(
		(file) =>
			INVARIANT_CHECK_INPUTS.has(file) ||
			file.startsWith(".github/workflows/") ||
			file.startsWith(".github/actions/") ||
			file.startsWith("docs/"),
	);
}

export function needsRustFmtCheck(staged) {
	return staged.some((file) => file.endsWith(".rs"));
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

function main() {
	const allStaged = list("diff", "--cached", "--name-only", "--no-renames");
	if (allStaged.length === 0) {
		return;
	}

	const staged = list("diff", "--cached", "--name-only", "--diff-filter=ACMR");
	if (staged.length > 0) {
		const { restage, skipped } = splitStaged(
			staged,
			list("diff", "--name-only"),
		);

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

	for (const [needed, script] of [
		[needsKeyCheck(allStaged), KEY_CHECK_SCRIPT],
		[needsLocaleCheck(allStaged), LOCALE_CHECK_SCRIPT],
		[needsInvariantCheck(allStaged), INVARIANT_CHECK_SCRIPT],
	]) {
		if (!needed) {
			continue;
		}
		const result = spawnSync(process.execPath, [script], {
			stdio: "inherit",
		});
		if (result.status !== 0) {
			process.exitCode = result.status ?? 1;
		}
	}

	if (needsRustFmtCheck(allStaged)) {
		const cargoEnvScript = resolve(import.meta.dirname, "cargo-env.mjs");
		const result = spawnSync(
			process.execPath,
			[
				cargoEnvScript,
				"cargo",
				"fmt",
				"--manifest-path",
				"crates/Cargo.toml",
				"--all",
				"--check",
			],
			{ stdio: "inherit" },
		);
		if (result.status !== 0) {
			process.exitCode = result.status ?? 1;
		}
	}
}

if (import.meta.url === pathToFileURL(resolve(process.argv[1] ?? "")).href) {
	main();
}
