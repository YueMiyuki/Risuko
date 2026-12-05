import assert from "node:assert/strict";
import {
	cpSync,
	mkdirSync,
	mkdtempSync,
	readFileSync,
	rmSync,
	writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import test from "node:test";

import { normalizeVersion, setVersion } from "./set-version.mjs";

const repoRoot = resolve(import.meta.dirname, "..");

function write(root, path, content) {
	const full = join(root, path);
	mkdirSync(dirname(full), { recursive: true });
	writeFileSync(full, content);
}

function fixture() {
	const root = mkdtempSync(join(tmpdir(), "risuko-set-version-"));
	write(
		root,
		"package.json",
		'{\n\t"name": "risuko",\n\t"version": "0.1.0"\n}\n',
	);
	write(
		root,
		"packages/risuko-cli/package.json",
		JSON.stringify(
			{
				name: "@risuko/cli",
				version: "0.1.0",
				optionalDependencies: {
					"@risuko/cli-darwin-arm64": "0.1.0",
					other: "^1.0.0",
				},
			},
			null,
			2,
		),
	);
	write(
		root,
		"packages/risuko-cli/npm/darwin-arm64/package.json",
		'{\n  "name": "@risuko/cli-darwin-arm64",\n  "version": "0.1.0"\n}\n',
	);
	write(
		root,
		"crates/Cargo.toml",
		'[workspace]\nmembers = ["risuko-bt"]\n\n[workspace.package]\nauthors = ["A"]\nversion = "0.1.0"\n\n[workspace.dependencies]\nserde = { version = "1" }\n\n[package]\nname = "risuko"\nversion.workspace = true\n',
	);
	write(
		root,
		"crates/risuko-bt/Cargo.toml",
		'[package]\nname = "risuko-bt"\nversion.workspace = true\n',
	);
	write(
		root,
		"crates/Cargo.lock",
		'[[package]]\nname = "risuko"\nversion = "0.1.0"\n\n[[package]]\nname = "risuko-bt"\nversion = "0.1.0"\n\n[[package]]\nname = "unrelated"\nversion = "0.1.0"\n',
	);
	return root;
}

test("normalizeVersion strips a leading v and rejects junk", () => {
	assert.equal(normalizeVersion("v1.2.3"), "1.2.3");
	assert.equal(normalizeVersion("1.2.3-beta.1"), "1.2.3-beta.1");
	assert.throws(() => normalizeVersion("1.2"));
	assert.throws(() => normalizeVersion("vnext"));
	assert.throws(() => normalizeVersion(undefined));
});

test("normalizeVersion follows strict SemVer", () => {
	assert.equal(normalizeVersion("1.2.3-0.3.7"), "1.2.3-0.3.7");
	assert.equal(normalizeVersion("1.2.3-x.7.z.92"), "1.2.3-x.7.z.92");
	assert.equal(normalizeVersion("1.2.3-rc.1+build.5"), "1.2.3-rc.1+build.5");
	assert.equal(
		normalizeVersion("1.2.3+20130313144700"),
		"1.2.3+20130313144700",
	);
	assert.equal(normalizeVersion("1.2.3-01a"), "1.2.3-01a");
	for (const bad of [
		"01.2.3",
		"1.02.3",
		"1.2.03",
		"1.2.3-01",
		"1.2.3-foo..bar",
		"1.2.3-",
		"1.2.3-foo.",
		"1.2.3-foo.01",
		"1.2.3+",
		"1.2.3+a..b",
		"1.2.3-rc_1",
	]) {
		assert.throws(() => normalizeVersion(bad), bad);
	}
});

test("setVersion rewrites every manifest and only workspace lock entries", () => {
	const root = fixture();
	try {
		const { version, changes } = setVersion(root, "v0.2.0-rc.1");
		assert.equal(version, "0.2.0-rc.1");
		assert.equal(changes.length, 5);
		assert.equal(
			JSON.parse(readFileSync(join(root, "package.json"), "utf8")).version,
			version,
		);
		const cli = JSON.parse(
			readFileSync(join(root, "packages/risuko-cli/package.json"), "utf8"),
		);
		assert.equal(cli.version, version);
		assert.equal(cli.optionalDependencies["@risuko/cli-darwin-arm64"], version);
		assert.equal(cli.optionalDependencies.other, "^1.0.0");
		const toml = readFileSync(join(root, "crates/Cargo.toml"), "utf8");
		assert.match(
			toml,
			/\[workspace\.package\]\nauthors = \["A"\]\nversion = "0\.2\.0-rc\.1"/,
		);
		assert.match(toml, /serde = \{ version = "1" \}/);
		const lock = readFileSync(join(root, "crates/Cargo.lock"), "utf8");
		assert.match(lock, /name = "risuko"\nversion = "0\.2\.0-rc\.1"/);
		assert.match(lock, /name = "risuko-bt"\nversion = "0\.2\.0-rc\.1"/);
		assert.match(lock, /name = "unrelated"\nversion = "0\.1\.0"/);
		assert.match(
			readFileSync(join(root, "package.json"), "utf8"),
			/^\t"version"/m,
		);
		assert.deepEqual(setVersion(root, "0.2.0-rc.1").changes, []);
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("setVersion updates CRLF Cargo.toml and Cargo.lock files and preserves CRLF line endings", () => {
	const root = fixture();
	try {
		for (const rel of [
			"crates/Cargo.toml",
			"crates/risuko-bt/Cargo.toml",
			"crates/Cargo.lock",
		]) {
			const full = join(root, rel);
			const content = readFileSync(full, "utf8").replace(/\n/g, "\r\n");
			writeFileSync(full, content);
		}
		const { version } = setVersion(root, "2.5.0");
		assert.equal(version, "2.5.0");
		const toml = readFileSync(join(root, "crates/Cargo.toml"), "utf8");
		assert.match(
			toml,
			/\[workspace\.package\]\r\nauthors = \["A"\]\r\nversion = "2\.5\.0"\r\n/,
		);
		const lock = readFileSync(join(root, "crates/Cargo.lock"), "utf8");
		assert.match(lock, /name = "risuko"\r\nversion = "2\.5\.0"\r\n/);
		assert.match(lock, /name = "risuko-bt"\r\nversion = "2\.5\.0"\r\n/);
		assert.match(lock, /name = "unrelated"\r\nversion = "0\.1\.0"\r\n/);
		assert.deepEqual(setVersion(root, "2.5.0").changes, []);
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("setVersion covers the real repository layout", () => {
	const root = mkdtempSync(join(tmpdir(), "risuko-set-version-repo-"));
	try {
		cpSync(join(repoRoot, "package.json"), join(root, "package.json"));
		cpSync(join(repoRoot, "packages"), join(root, "packages"), {
			recursive: true,
			filter: (src) => !src.includes("node_modules"),
		});
		mkdirSync(join(root, "crates"));
		for (const file of ["Cargo.toml", "Cargo.lock"]) {
			cpSync(join(repoRoot, "crates", file), join(root, "crates", file));
		}
		const members = readFileSync(join(repoRoot, "crates/Cargo.toml"), "utf8")
			.match(/^members\s*=\s*\[([^\]]*)\]/m)[1]
			.match(/"([^"]+)"/g)
			.map((m) => m.slice(1, -1));
		for (const member of members) {
			cpSync(
				join(repoRoot, "crates", member, "Cargo.toml"),
				join(root, "crates", member, "Cargo.toml"),
			);
		}
		setVersion(root, "99.0.0");
		const lock = readFileSync(join(root, "crates/Cargo.lock"), "utf8");
		for (const name of [
			"risuko",
			"risuko-core",
			"risuko-desktop",
			"risuko-mobile",
			"risuko-bt",
			"risuko-engine",
			"risuko-cli",
			"risuko-napi",
		]) {
			assert.match(
				lock,
				new RegExp(`name = "${name}"\\nversion = "99\\.0\\.0"`),
				name,
			);
		}
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});
