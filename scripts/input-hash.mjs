import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, lstatSync, readFileSync, readlinkSync } from "node:fs";
import { dirname, join, relative, resolve } from "node:path";

export const PROJECT_ROOT = resolve(import.meta.dirname, "..");

const SHARED_INPUTS = [
	".cargo/",
	"crates/Cargo.lock",
	"crates/Cargo.toml",
	"crates/clippy.toml",
	"crates/icons/",
	"scripts/android-jni-libs.mjs",
	"scripts/bundle-desktop.mjs",
	"scripts/cargo-env.mjs",
	"scripts/ci-passes.mjs",
	"scripts/input-hash.mjs",
	"scripts/target-cache.mjs",
	"scripts/test-rust.mjs",
	"src/shared/",
	"static/",
];

export const RUST_INPUTS = [...SHARED_INPUTS, "crates/"];

const FLAG_PATTERN =
	/^(RUSTFLAGS|RUSTDOCFLAGS|RUSTC|RUSTC_WRAPPER|RUST_TEST_\w+|CARGO_ENCODED_RUSTFLAGS|CARGO_(BUILD|PROFILE|TARGET|RESOLVER|UNSTABLE)_\w+|RISUKO_\w+)$/;

export function toPosix(path) {
	return path.replaceAll("\\", "/");
}

export function matches(path, inputs) {
	return inputs.some((input) =>
		input.endsWith("/") ? path.startsWith(input) : path === input,
	);
}

export function listFiles(root = PROJECT_ROOT) {
	return execFileSync(
		"git",
		["ls-files", "-z", "--cached", "--others", "--exclude-standard"],
		{ cwd: root, encoding: "utf8", maxBuffer: 1 << 28 },
	)
		.split("\0")
		.filter((path) => path && existsSync(join(root, path)))
		.sort();
}

export function hashFiles(files, root = PROJECT_ROOT) {
	const digests = new Map();
	for (const file of files) {
		const path = join(root, file);
		const stat = lstatSync(path);
		const link = stat.isSymbolicLink();
		digests.set(
			file,
			createHash("sha256")
				.update(link ? "link" : stat.mode & 0o111 ? "x" : "-")
				.update(link ? readlinkSync(path) : readFileSync(path))
				.digest("hex"),
		);
	}
	return digests;
}

export function combine(digests, extra = []) {
	const hash = createHash("sha256");
	for (const line of extra) {
		hash.update(`${line}\n`);
	}
	for (const [file, digest] of digests) {
		hash.update(`${file}\0${digest}\n`);
	}
	return hash.digest("hex");
}

export function flagLines(env = process.env) {
	return Object.keys(env)
		.filter((name) => FLAG_PATTERN.test(name))
		.sort()
		.map((name) => `${name}=${env[name]}`);
}

export function dependencyClosure(packages, name) {
	const byName = new Map(packages.map((pkg) => [pkg.name, pkg]));
	const seen = new Set();
	const queue = [name];
	while (queue.length > 0) {
		const current = queue.pop();
		if (seen.has(current)) {
			continue;
		}
		seen.add(current);
		for (const dep of byName.get(current)?.dependencies ?? []) {
			if (dep.path && byName.has(dep.name)) {
				queue.push(dep.name);
			}
		}
	}
	return [...seen].sort();
}

export function packageInputs(packages, name, root = PROJECT_ROOT) {
	const closure = new Set(dependencyClosure(packages, name));
	const inputs = [...SHARED_INPUTS];
	for (const pkg of packages) {
		const dir = toPosix(relative(root, dirname(pkg.manifest_path)));
		if (dir === "crates") {
			if (closure.has(pkg.name)) {
				inputs.push("crates/src/", "crates/build.rs");
			}
			continue;
		}
		inputs.push(`${dir}/Cargo.toml`);
		if (closure.has(pkg.name)) {
			inputs.push(`${dir}/`);
		}
	}
	return inputs;
}

export function packageKeys({ packages, digests, extra, root = PROJECT_ROOT }) {
	const keys = new Map();
	for (const pkg of packages) {
		const inputs = packageInputs(packages, pkg.name, root);
		const selected = [...digests].filter(([file]) => matches(file, inputs));
		keys.set(pkg.name, combine(selected, [pkg.name, ...extra]));
	}
	return keys;
}
