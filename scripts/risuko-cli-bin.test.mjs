import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { join, resolve } from "node:path";
import test from "node:test";

const require = createRequire(import.meta.url);
const {
	getBinaryPath,
	platformArchMap,
} = require("../packages/risuko-cli/bin.js");

const REPO_ROOT = resolve(import.meta.dirname, "..");
const CLI_PKG_DIR = join(REPO_ROOT, "packages", "risuko-cli");

test("resolves Android and desktop platform binaries via optionalDependencies", () => {
	const cases = [
		["android", "arm64", "@risuko/cli-android-arm64", "risuko"],
		["android", "arm", "@risuko/cli-android-arm", "risuko"],
		["android", "x64", "@risuko/cli-android-x64", "risuko"],
		["android", "ia32", "@risuko/cli-android-ia32", "risuko"],
		["darwin", "arm64", "@risuko/cli-darwin-arm64", "risuko"],
		["darwin", "x64", "@risuko/cli-darwin-x64", "risuko"],
		["linux", "arm64", "@risuko/cli-linux-arm64-gnu", "risuko"],
		["linux", "x64", "@risuko/cli-linux-x64-gnu", "risuko"],
		["win32", "arm64", "@risuko/cli-win32-arm64-msvc", "risuko.exe"],
		["win32", "x64", "@risuko/cli-win32-x64-msvc", "risuko.exe"],
	];

	for (const [platform, arch, pkgName, binaryName] of cases) {
		const resolved = getBinaryPath(platform, arch, {
			resolvePackage: (specifier) => {
				assert.equal(specifier, `${pkgName}/package.json`);
				return join("/fake/node_modules", pkgName, "package.json");
			},
			existsSync: () => false,
		});
		assert.equal(resolved, join("/fake/node_modules", pkgName, binaryName));
	}
});

test("falls back to local npm/<dir>/<binary> path when package is not in node_modules", () => {
	const cases = [
		["android", "arm64", "android-arm64", "risuko"],
		["android", "arm", "android-arm", "risuko"],
		["android", "x64", "android-x64", "risuko"],
		["android", "ia32", "android-ia32", "risuko"],
		["linux", "x64", "linux-x64-gnu", "risuko"],
		["win32", "x64", "win32-x64-msvc", "risuko.exe"],
	];

	for (const [platform, arch, npmDir, binaryName] of cases) {
		const expected = join("/pkg", "npm", npmDir, binaryName);
		const resolved = getBinaryPath(platform, arch, {
			resolvePackage: () => {
				throw new Error("MODULE_NOT_FOUND");
			},
			existsSync: (candidate) => candidate === expected,
			baseDir: "/pkg",
		});
		assert.equal(resolved, expected);
	}
});

test("reports clear errors for unsupported platforms, architectures, and missing packages", () => {
	assert.throws(
		() => getBinaryPath("freebsd", "x64"),
		/Unsupported platform: freebsd/,
	);
	assert.throws(
		() => getBinaryPath("android", "riscv64"),
		/Unsupported architecture: android-riscv64/,
	);
	assert.throws(
		() =>
			getBinaryPath("android", "arm64", {
				resolvePackage: () => {
					throw new Error("MODULE_NOT_FOUND");
				},
				existsSync: () => false,
				baseDir: "/pkg",
			}),
		/Package @risuko\/cli-android-arm64 is not installed/,
	);
});

test("bin.js, package.json, npm subpackages, and publish-npm.yml stay in sync", () => {
	const mainPkg = JSON.parse(
		readFileSync(join(CLI_PKG_DIR, "package.json"), "utf8"),
	);
	const npmDirs = readdirSync(join(CLI_PKG_DIR, "npm"), { withFileTypes: true })
		.filter((entry) => entry.isDirectory())
		.map((entry) => entry.name)
		.sort();

	const mappedPackages = new Map();
	for (const [platform, arches] of Object.entries(platformArchMap)) {
		for (const [arch, [pkgName, binaryName]] of Object.entries(arches)) {
			mappedPackages.set(pkgName, { platform, arch, binaryName });
		}
	}

	assert.deepEqual(
		Object.keys(mainPkg.optionalDependencies).sort(),
		[...mappedPackages.keys()].sort(),
	);

	const publishWorkflow = readFileSync(
		join(REPO_ROOT, ".github", "workflows", "publish-npm.yml"),
		"utf8",
	);
	const cliJobSection = publishWorkflow.slice(
		publishWorkflow.indexOf("  build-cli:"),
		publishWorkflow.indexOf("  build-napi:"),
	);
	const workflowNpmDirs = [
		...cliJobSection.matchAll(/^\s*npm_dir:\s*(\S+)\s*$/gm),
	]
		.map((m) => m[1])
		.sort();

	assert.deepEqual(workflowNpmDirs, npmDirs);

	for (const npmDir of npmDirs) {
		const subPkg = JSON.parse(
			readFileSync(join(CLI_PKG_DIR, "npm", npmDir, "package.json"), "utf8"),
		);
		const mapping = mappedPackages.get(subPkg.name);
		assert.ok(mapping, `Missing bin.js mapping for ${subPkg.name}`);
		assert.equal(subPkg.name, `@risuko/cli-${npmDir}`);
		assert.equal(subPkg.version, mainPkg.version);
		assert.equal(mainPkg.optionalDependencies[subPkg.name], mainPkg.version);
		assert.deepEqual(subPkg.os, [mapping.platform]);
		assert.deepEqual(subPkg.cpu, [mapping.arch]);
		assert.deepEqual(subPkg.files, [mapping.binaryName]);
	}
});
