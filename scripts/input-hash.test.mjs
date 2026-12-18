import assert from "node:assert/strict";
import {
	chmodSync,
	mkdtempSync,
	rmSync,
	symlinkSync,
	writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import {
	dependencyClosure,
	flagLines,
	hashFiles,
	listFiles,
	matches,
	packageInputs,
	packageKeys,
	RUST_INPUTS,
} from "./input-hash.mjs";

const ROOT = "/repo";
const local = (name) => ({ name, path: `/repo/crates/${name}` });
const PACKAGES = [
	{
		name: "util",
		manifest_path: "/repo/crates/util/Cargo.toml",
		dependencies: [{ name: "serde" }],
	},
	{
		name: "engine",
		manifest_path: "/repo/crates/engine/Cargo.toml",
		dependencies: [local("util")],
	},
	{
		name: "desktop",
		manifest_path: "/repo/crates/desktop/Cargo.toml",
		dependencies: [local("engine")],
	},
	{
		name: "cli",
		manifest_path: "/repo/crates/cli/Cargo.toml",
		dependencies: [local("util")],
	},
	{
		name: "risuko",
		manifest_path: "/repo/crates/Cargo.toml",
		dependencies: [local("desktop"), local("cli")],
	},
];
const FILES = {
	".cargo/config.toml": "a",
	"android/app/build.gradle.kts": "b",
	"crates/Cargo.lock": "c",
	"crates/Cargo.toml": "d",
	"crates/build.rs": "e",
	"crates/cli/Cargo.toml": "f",
	"crates/cli/src/main.rs": "g",
	"crates/desktop/src/lib.rs": "h",
	"crates/engine/src/lib.rs": "i",
	"crates/src/main.rs": "j",
	"crates/util/src/lib.rs": "k",
	"src/shared/locales/en-US/app.json": "l",
};

function changed(file, extra = ["rustc 1"]) {
	const keys = (files, lines) =>
		packageKeys({
			packages: PACKAGES,
			digests: new Map(Object.entries(files)),
			extra: lines,
			root: ROOT,
		});
	const before = keys(FILES, ["rustc 1"]);
	const after = keys(file ? { ...FILES, [file]: "new" } : FILES, extra);
	return [...before]
		.filter(([name, key]) => after.get(name) !== key)
		.map(([name]) => name)
		.sort();
}

const ALL = ["cli", "desktop", "engine", "risuko", "util"];

test("matches directories by prefix and files by name", () => {
	assert.equal(matches("crates/src/main.rs", ["crates/"]), true);
	assert.equal(matches("crates", ["crates/"]), false);
	assert.equal(matches("crates/Cargo.toml.bak", ["crates/Cargo.toml"]), false);
});

test("follows path dependencies through every crate", () => {
	assert.deepEqual(dependencyClosure(PACKAGES, "desktop"), [
		"desktop",
		"engine",
		"util",
	]);
});

test("a crate's change reaches that crate and everything above it", () => {
	assert.deepEqual(changed("crates/util/src/lib.rs"), ALL);
	assert.deepEqual(changed("crates/engine/src/lib.rs"), [
		"desktop",
		"engine",
		"risuko",
	]);
	assert.deepEqual(changed("crates/cli/src/main.rs"), ["cli", "risuko"]);
	assert.deepEqual(changed("crates/src/main.rs"), ["risuko"]);
	assert.deepEqual(changed("crates/build.rs"), ["risuko"]);
});

test("shared inputs, manifests, the toolchain and flags reach every crate", () => {
	for (const file of [
		".cargo/config.toml",
		"crates/Cargo.lock",
		"crates/Cargo.toml",
		"crates/cli/Cargo.toml",
		"src/shared/locales/en-US/app.json",
	]) {
		assert.deepEqual(changed(file), ALL, file);
	}
	assert.deepEqual(changed("", ["rustc 2"]), ALL);
	assert.deepEqual(changed("", ["rustc 1", "RUSTFLAGS=-g"]), ALL);
});

test("files no crate reads change nothing", () => {
	assert.deepEqual(changed("android/app/build.gradle.kts"), []);
	assert.deepEqual(changed("README.md"), []);
});

test("a new file in a crate changes its key", () => {
	assert.deepEqual(changed("crates/cli/tests/new.rs"), ["cli", "risuko"]);
});

test("picks up the variables that change a build and leaves out the rest", () => {
	assert.deepEqual(
		flagLines({
			RUSTFLAGS: "-g",
			PATH: "/bin",
			CARGO_PROFILE_DEV_DEBUG: "0",
			CARGO_HOME: "/home/x/.cargo",
			RISUKO_NO_SIZE_FLAGS: "1",
			GITHUB_TOKEN: "x",
		}),
		["CARGO_PROFILE_DEV_DEBUG=0", "RISUKO_NO_SIZE_FLAGS=1", "RUSTFLAGS=-g"],
	);
});

test("the real file list has every kind of input", () => {
	const files = listFiles().filter((file) => matches(file, RUST_INPUTS));
	for (const file of [
		".cargo/config.toml",
		"crates/Cargo.lock",
		"crates/risuko-engine/src/lib.rs",
		"scripts/bundle-desktop.mjs",
		"src/shared/configKeys.json",
	]) {
		assert.ok(files.includes(file), file);
	}
	assert.ok(!files.some((file) => file.startsWith("crates/target/")));
	const [digest] = hashFiles(["crates/Cargo.lock"]).values();
	assert.match(digest, /^[0-9a-f]{64}$/);
});

test("every workspace manifest is an input of every crate", () => {
	const inputs = packageInputs(PACKAGES, "util", ROOT);
	assert.ok(inputs.includes("crates/desktop/Cargo.toml"));
	assert.ok(!inputs.includes("crates/desktop/"));
});

test("content and the executable bit both change a digest", (t) => {
	const root = mkdtempSync(join(tmpdir(), "input-hash-"));
	t.after(() => rmSync(root, { recursive: true, force: true }));
	const digest = () => hashFiles(["run.sh"], root).get("run.sh");
	writeFileSync(join(root, "run.sh"), "a", { mode: 0o644 });
	const plain = digest();
	writeFileSync(join(root, "run.sh"), "b");
	assert.notEqual(digest(), plain);
	writeFileSync(join(root, "run.sh"), "a");
	assert.equal(digest(), plain);
	if (process.platform !== "win32") {
		chmodSync(join(root, "run.sh"), 0o755);
		assert.notEqual(digest(), plain);
		symlinkSync(root, join(root, "link"));
		assert.equal(hashFiles(["link"], root).size, 1);
	}
});
