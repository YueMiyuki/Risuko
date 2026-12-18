#!/usr/bin/env node
import { execFileSync, spawn, spawnSync } from "node:child_process";
import {
	closeSync,
	existsSync,
	mkdtempSync,
	openSync,
	readFileSync,
	rmSync,
	writeFileSync,
} from "node:fs";
import { availableParallelism, release, tmpdir } from "node:os";
import { basename, dirname, join, relative, resolve } from "node:path";
import { createInterface } from "node:readline";
import { pathToFileURL } from "node:url";
import { parseArgs } from "node:util";
import {
	flagLines,
	hashFiles,
	listFiles,
	matches,
	PROJECT_ROOT,
	packageInputs,
	packageKeys,
	toPosix,
} from "./input-hash.mjs";
import { liveUnits, pruneUnits } from "./target-cache.mjs";

const MANIFEST = join(PROJECT_ROOT, "crates", "Cargo.toml");
const CARGO_ENV = join(PROJECT_ROOT, "scripts", "cargo-env.mjs");
const UNTESTED = new Set(["risuko-napi"]);

// Their tests share one process-wide engine, so each test gets its own process
const ISOLATED = new Set(["ui_tests", "risuko_core"]);

// These depend on how fast the machine is, so they run once nothing else does
const QUIET = new Map([
	["swarm", ["a_small_torrent_is_not_paced_by_the_housekeeping_tick"]],
	[
		"queue",
		[
			"a_new_task_is_saved_before_a_kill_can_lose_it",
			"a_queue_of_small_files_is_not_paced_by_the_scheduler_tick",
		],
	],
	[
		"http_features",
		["bytes_still_held_in_memory_count_toward_the_lowest_speed"],
	],
]);
const MAX_RERUNS = 5;

const MAX_PASSES = 400;
const MAX_SECONDS = 600;

export function parseSummary(output) {
	const totals = { passed: 0, failed: 0, ignored: 0 };
	for (const match of output.matchAll(
		/^test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored;/gm,
	)) {
		totals.passed += Number(match[1]);
		totals.failed += Number(match[2]);
		totals.ignored += Number(match[3]);
	}
	return totals;
}

export function jobArgs({ test, skip = [] }) {
	if (test) {
		return ["--exact", test];
	}
	return skip.length > 0
		? ["--exact", ...skip.flatMap((name) => ["--skip", name])]
		: [];
}

export function failedTests(output) {
	return [
		...output.matchAll(/^test (\S+)(?: - should panic)? \.\.\. FAILED\r?$/gm),
	].map((match) => match[1]);
}

export function parseTestList(output) {
	return output
		.split(/\r?\n/)
		.filter((line) => line.endsWith(": test"))
		.map((line) => line.slice(0, -": test".length));
}

export function failureText(output) {
	const start = output.indexOf("\nfailures:\n");
	return (start === -1 ? output.slice(-8000) : output.slice(start)).trim();
}

export function parseDepInfo(text) {
	const files = new Set();
	for (const line of text.split(/\r?\n/)) {
		const split = line.search(/:( |$)/);
		if (split === -1 || line.startsWith("#")) {
			continue;
		}
		for (const part of line.slice(split + 1).split(/(?<!\\) /)) {
			const file = part.trim().replaceAll("\\ ", " ");
			if (file) {
				files.add(file);
			}
		}
	}
	return [...files];
}

export function parseRerunPaths(text) {
	return [...text.matchAll(/^cargo::?rerun-if-changed=(.+?)\r?$/gm)].map(
		(match) => match[1],
	);
}

export function depInfoPath(artifact) {
	const dir = dirname(artifact);
	const stem = basename(artifact).replace(
		/\.(exe|rlib|rmeta|dylib|so|dll)$/,
		"",
	);
	return join(
		dir,
		`${/\.(rlib|rmeta)$/.test(artifact) ? stem.replace(/^lib/, "") : stem}.d`,
	);
}

export function prunePasses(passes, limit = MAX_PASSES) {
	return Object.fromEntries(
		Object.entries(passes)
			.sort(([, a], [, b]) => b.at - a.at)
			.slice(0, limit),
	);
}

function cargoMetadata() {
	return JSON.parse(
		execFileSync(
			"cargo",
			[
				"metadata",
				"--manifest-path",
				MANIFEST,
				"--no-deps",
				"--format-version",
				"1",
			],
			{
				encoding: "utf8",
				maxBuffer: 1 << 28,
				stdio: ["ignore", "pipe", "inherit"],
			},
		),
	);
}

function readPasses(path) {
	try {
		return JSON.parse(readFileSync(path, "utf8"));
	} catch {
		return {};
	}
}

async function buildTests(names, packages) {
	const child = spawn(
		process.execPath,
		[
			CARGO_ENV,
			"cargo",
			"test",
			"--manifest-path",
			MANIFEST,
			"--no-run",
			"--lib",
			"--bins",
			"--tests",
			"--locked",
			"--message-format=json-render-diagnostics",
			...names.flatMap((name) => ["-p", name]),
		],
		{ cwd: PROJECT_ROOT, stdio: ["ignore", "pipe", "inherit"] },
	);
	const closed = new Promise((done) => child.on("close", done));
	const binaries = [];
	const inputs = [];
	const units = [];
	for await (const line of createInterface({ input: child.stdout })) {
		if (!line.startsWith("{")) {
			continue;
		}
		const message = JSON.parse(line);
		if (message.filenames || message.out_dir) {
			units.push(message);
		}
		const pkg = packages.find(({ id }) => id === message.package_id);
		if (!pkg) {
			continue;
		}
		if (message.reason === "build-script-executed") {
			inputs.push({
				pkg,
				output: join(message.out_dir, "..", "run", "stdout"),
			});
		} else if (message.reason === "compiler-artifact") {
			inputs.push({ pkg, depInfo: depInfoPath(message.filenames[0]) });
			if (message.profile.test && message.executable) {
				binaries.push({
					exe: message.executable,
					name: message.target.name,
					dir: dirname(pkg.manifest_path),
				});
			}
		}
	}
	return { code: await closed, binaries, inputs, units };
}

function inputPaths({ depInfo, output }) {
	if (depInfo) {
		return existsSync(depInfo)
			? parseDepInfo(readFileSync(depInfo, "utf8"))
			: [];
	}
	return parseRerunPaths(readFileSync(output, "utf8"));
}

function undeclaredInputs(built, packages) {
	const missing = new Set();
	for (const entry of built) {
		const declared = packageInputs(packages, entry.pkg.name);
		const base = entry.depInfo
			? dirname(MANIFEST)
			: dirname(entry.pkg.manifest_path);
		for (const file of inputPaths(entry)) {
			const path = toPosix(relative(PROJECT_ROOT, resolve(base, file)));
			const outside = path.startsWith("..") || /^[A-Za-z]:/.test(path);
			const generated = path.startsWith("crates/target/");
			const covered = matches(path, declared) || matches(`${path}/`, declared);
			if (!outside && !generated && !covered) {
				missing.add(`${entry.pkg.name}: ${path}`);
			}
		}
	}
	return [...missing];
}

// Output goes to a file because processes that tests leave behind would hold a pipe open
function runJob(job, threads, log) {
	const { binary, test } = job;
	return new Promise((done) => {
		const started = performance.now();
		const fd = openSync(log, "w");
		const child = spawn(binary.exe, jobArgs(job), {
			cwd: binary.dir,
			env: { RUST_TEST_THREADS: String(threads), ...process.env },
			stdio: ["ignore", fd, fd],
		});
		closeSync(fd);
		const timer = setTimeout(() => child.kill("SIGKILL"), MAX_SECONDS * 1000);
		const finish = (status, error = "") => {
			clearTimeout(timer);
			const output = readFileSync(log, "utf8") + error;
			const totals = parseSummary(output);
			const ran = totals.passed + totals.failed + totals.ignored > 0;
			done({
				label: test ? `${binary.name}::${test}` : binary.name,
				binary,
				test,
				output: test && !ran ? `${output}\nNo test is named ${test}` : output,
				ok:
					status === 0 && /^test result: ok\./m.test(output) && (!test || ran),
				status,
				seconds: (performance.now() - started) / 1000,
				...totals,
			});
		};
		child.on("error", (error) => finish("not started", String(error)));
		child.on("exit", (code, signal) => finish(signal ?? code));
	});
}

async function runAll(binaries) {
	const cores = availableParallelism();
	const whole = [];
	const single = [];
	const quiet = [];
	for (const binary of binaries) {
		if (!ISOLATED.has(binary.name)) {
			const skip = QUIET.get(binary.name) ?? [];
			whole.push({ binary, skip });
			quiet.push(...skip.map((test) => ({ binary, test })));
			continue;
		}
		const list = spawnSync(binary.exe, ["--list", "--format", "terse"], {
			cwd: binary.dir,
			encoding: "utf8",
			maxBuffer: 1 << 28,
		});
		if (list.status !== 0) {
			throw new Error(`${binary.name} --list failed: ${list.stderr}`);
		}
		for (const test of parseTestList(list.stdout)) {
			single.push({ binary, test });
		}
	}
	const queue = [...whole, ...single];
	const results = [];
	const logs = mkdtempSync(join(tmpdir(), "risuko-tests-"));
	const worker = async () => {
		for (let job = queue.shift(); job; job = queue.shift()) {
			const log = join(logs, `${queue.length}.txt`);
			results.push(await runJob(job, cores * 4, log));
		}
	};
	await Promise.all(
		Array.from({ length: whole.length + cores * 2 }, () => worker()),
	);
	const calm = async () => {
		for (let job = quiet.shift(); job; job = quiet.shift()) {
			const log = join(logs, `quiet-${quiet.length}.txt`);
			results.push(await runJob(job, cores, log));
		}
	};
	const quietNames = new Set(
		quiet.map(({ binary, test }) => binary.name + test),
	);
	await Promise.all(
		Array.from({ length: Math.max(1, Math.floor(cores / 4)) }, () => calm()),
	);
	const suspects = results
		.filter(({ ok, status }) => !ok && status !== "SIGKILL")
		.flatMap(({ binary, test, output }) =>
			(test ? [test] : failedTests(output)).map((name) => ({
				binary,
				test: name,
			})),
		)
		.filter(({ binary, test }) => !quietNames.has(binary.name + test));
	const passAlone = [];
	if (suspects.length <= MAX_RERUNS) {
		for (const [index, job] of suspects.entries()) {
			const log = join(logs, `alone-${index}.txt`);
			if ((await runJob(job, cores, log)).ok) {
				passAlone.push(`${job.binary.name}::${job.test}`);
			}
		}
	}
	rmSync(logs, { recursive: true, force: true, maxRetries: 5 });
	return { results, passAlone };
}

function findPackage(packages, name) {
	const pkg = packages.find((candidate) => candidate.name === name);
	if (!pkg) {
		throw new Error(`No such package: ${name}`);
	}
	return pkg;
}

function report(results, passAlone, slowest) {
	for (const { label, output, ok, status } of results) {
		if (!ok) {
			console.error(`\n=== ${label} (${status})\n${failureText(output)}`);
		}
	}
	for (const label of passAlone) {
		console.error(
			`\n${label} failed above and then passed when run alone, so load or another test affects it. This run still fails. If the test depends on how fast the machine is, add it to QUIET in scripts/test-rust.mjs`,
		);
	}
	const bySpeed = results.toSorted((a, b) => b.seconds - a.seconds);
	for (const { label, seconds } of bySpeed.slice(0, slowest)) {
		console.log(`${seconds.toFixed(2)} s ${label}`);
	}
}

export function packageTotals(results) {
	const totals = { passed: 0, failed: 0, ignored: 0 };
	for (const result of results) {
		totals.passed += result.passed;
		totals.failed += result.failed;
		totals.ignored += result.ignored;
	}
	return { ...totals, ok: results.length > 0 && results.every(({ ok }) => ok) };
}

async function main() {
	const { values } = parseArgs({
		options: {
			force: { type: "boolean", default: false },
			"no-run": { type: "boolean", default: false },
			prune: { type: "boolean", default: false },
			package: { type: "string", short: "p", multiple: true },
			slowest: { type: "string", default: "0" },
		},
	});
	const started = performance.now();
	const since = (from) => ((performance.now() - from) / 1000).toFixed(1);
	const { packages, target_directory: targetDir } = cargoMetadata();
	const names = (
		values.package ??
		packages.map(({ name }) => name).filter((name) => !UNTESTED.has(name))
	).sort();
	const dirOf = new Map(
		names.map((name) => [
			name,
			dirname(findPackage(packages, name).manifest_path),
		]),
	);

	const extra = [
		execFileSync("rustc", ["-vV"], { encoding: "utf8" }),
		`${process.platform} ${process.arch} ${release()}`,
		process.env.ImageVersion ?? "",
		`selected ${names.join(" ")}`,
		...flagLines(),
	];
	const currentKeys = () =>
		packageKeys({ packages, digests: hashFiles(listFiles()), extra });
	const keys = currentKeys();
	const passesPath = join(targetDir, "test-passes.json");
	const passes = readPasses(passesPath);
	const earlier = (name) => !values.force && passes[keys.get(name)];
	const pending = names.filter((name) => !earlier(name));
	if (pending.length > 0 || values["no-run"] || values.prune) {
		const build = await buildTests(names, packages);
		if (build.code !== 0) {
			return build.code ?? 1;
		}
		const undeclared = undeclaredInputs(build.inputs, packages);
		if (undeclared.length > 0) {
			console.error(
				`These files are compiled in but missing from scripts/input-hash.mjs:\n${undeclared.join("\n")}`,
			);
			return 1;
		}
		console.log(`Built in ${since(started)} s`);
		if (values.prune) {
			pruneUnits(liveUnits(build.units));
		}
		if (values["no-run"]) {
			return 0;
		}
		const ran = performance.now();
		const dirs = new Set(pending.map((name) => dirOf.get(name)));
		const { results, passAlone } = await runAll(
			build.binaries.filter(({ dir }) => dirs.has(dir)),
		);
		report(results, passAlone, Number(values.slowest));

		const keysAfter = currentKeys();
		let failed = false;
		for (const name of pending) {
			const {
				ok,
				passed,
				failed: broken,
				ignored,
			} = packageTotals(
				results.filter(({ binary }) => binary.dir === dirOf.get(name)),
			);
			console.log(
				`${name}: ${passed} passed, ${broken} failed, ${ignored} ignored`,
			);
			failed ||= !ok;
			if (ok && keysAfter.get(name) === keys.get(name)) {
				passes[keys.get(name)] = { name, passed, at: Date.now() };
			}
		}
		writeFileSync(passesPath, JSON.stringify(prunePasses(passes)));
		console.log(`${failed ? "FAILED" : "Passed"}, tests took ${since(ran)} s`);
		if (failed) {
			return 1;
		}
	}
	for (const name of names.filter((name) => !pending.includes(name))) {
		const { passed, at } = passes[keys.get(name)];
		console.log(
			`${name}: ${passed} passed on ${new Date(at).toISOString()} with the same inputs`,
		);
	}
	console.log(`Done in ${since(started)} s`);
	return 0;
}

if (import.meta.url === pathToFileURL(resolve(process.argv[1] ?? "")).href) {
	process.exitCode = await main();
}
