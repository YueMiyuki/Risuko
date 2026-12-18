#!/usr/bin/env node
import { execFileSync } from "node:child_process";
import {
	existsSync,
	mkdirSync,
	readdirSync,
	readFileSync,
	rmSync,
	utimesSync,
	writeFileSync,
} from "node:fs";
import { basename, dirname, join, relative, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import {
	combine,
	hashFiles,
	listFiles,
	matches,
	PROJECT_ROOT,
	RUST_INPUTS,
	toPosix,
} from "./input-hash.mjs";

const TARGET = join(PROJECT_ROOT, "crates", "target");
const SNAPSHOT = join(TARGET, "cached-inputs.json");
const UNCHANGED = new Date("2001-01-01T00:00:00Z");

export function snapshot(digests) {
	const entries = new Map(digests);
	const children = new Map();
	for (const file of digests.keys()) {
		for (let path = file; path.includes("/"); ) {
			const dir = path.slice(0, path.lastIndexOf("/"));
			children.set(dir, (children.get(dir) ?? new Set()).add(basename(path)));
			path = dir;
		}
	}
	for (const [dir, names] of children) {
		entries.set(`${dir}/`, combine([], [...names].sort()));
	}
	return entries;
}

export function unchangedPaths(before, after) {
	return [...after]
		.filter(([path, digest]) => before[path] === digest)
		.map(([path]) => path);
}

export function liveUnits(messages, target = TARGET) {
	const live = new Set();
	for (const message of messages) {
		const out =
			message.reason === "build-script-executed"
				? message.out_dir
				: message.reason === "compiler-artifact"
					? dirname(message.filenames[0])
					: "";
		const unit = out && toPosix(relative(target, dirname(out)));
		if (unit && !unit.startsWith("..")) {
			live.add(unit);
		}
	}
	return live;
}

function currentSnapshot() {
	return snapshot(
		hashFiles(listFiles().filter((file) => matches(file, RUST_INPUTS))),
	);
}

// Cargo compares times for build script inputs, and a checkout makes every file look new
function restore() {
	if (!existsSync(SNAPSHOT)) {
		console.log("No cached target directory");
		return;
	}
	const before = JSON.parse(readFileSync(SNAPSHOT, "utf8"));
	const current = currentSnapshot();
	const unchanged = unchangedPaths(before, current);
	for (const path of unchanged) {
		utimesSync(join(PROJECT_ROOT, path), UNCHANGED, UNCHANGED);
	}
	console.log(`${unchanged.length} of ${current.size} inputs unchanged`);
}

export function pruneUnits(live) {
	if (live.size === 0) {
		throw new Error("cargo reported no artifacts, so nothing was pruned");
	}
	let removed = 0;
	const roots = new Set([...live].map((unit) => dirname(dirname(unit))));
	for (const root of roots) {
		for (const name of readdirSync(join(TARGET, root))) {
			for (const hash of readdirSync(join(TARGET, root, name))) {
				if (!live.has(`${root}/${name}/${hash}`)) {
					rmSync(join(TARGET, root, name, hash), {
						recursive: true,
						force: true,
					});
					removed += 1;
				}
			}
		}
	}
	console.log(`Kept ${live.size} units, removed ${removed}`);
}

export function withJsonMessages(cargoArgs) {
	const split = cargoArgs.indexOf("--");
	const at = split === -1 ? cargoArgs.length : split;
	return [
		...cargoArgs.slice(0, at),
		"--message-format=json",
		...cargoArgs.slice(at),
	];
}

function prune(cargoArgs) {
	const output = execFileSync(
		process.execPath,
		[
			join(PROJECT_ROOT, "scripts", "cargo-env.mjs"),
			...withJsonMessages(cargoArgs),
		],
		{
			cwd: PROJECT_ROOT,
			encoding: "utf8",
			maxBuffer: 1 << 30,
			stdio: ["ignore", "pipe", "inherit"],
		},
	);
	const messages = output
		.split("\n")
		.filter((line) => line.startsWith("{"))
		.map((line) => JSON.parse(line));
	pruneUnits(liveUnits(messages));
}

function save(cargoArgs) {
	if (cargoArgs.length > 0) {
		prune(cargoArgs);
	}
	mkdirSync(TARGET, { recursive: true });
	writeFileSync(
		SNAPSHOT,
		JSON.stringify(Object.fromEntries(currentSnapshot())),
	);
}

if (import.meta.url === pathToFileURL(resolve(process.argv[1] ?? "")).href) {
	const [command, ...cargoArgs] = process.argv.slice(2);
	if (command === "restore") {
		restore();
	} else if (command === "save") {
		save(cargoArgs);
	} else {
		throw new Error("Usage: target-cache.mjs restore | save [cargo ...]");
	}
}
