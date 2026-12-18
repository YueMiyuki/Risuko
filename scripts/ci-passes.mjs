#!/usr/bin/env node
import { execFileSync } from "node:child_process";
import { appendFileSync } from "node:fs";
import { basename, resolve } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { pathToFileURL } from "node:url";
import {
	combine,
	hashFiles,
	listFiles,
	matches,
	RUST_INPUTS,
} from "./input-hash.mjs";

const RUST = [...RUST_INPUTS, ".github/actions/", ".github/workflows/ci.yml"];

const DOCS = ["AGENTS.md", "README.md", "README-CN.md", "docs/", ".github/"];

const CODEQL_FILES =
	/\.([cm]?[jt]sx?|json|ya?ml|x?html?|vue|hbs|ejs|njk)$|(^|\/)\.[^/]+$/;

const PREVIEW = {
	only: [""],
	except: DOCS,
	also: [".github/actions/", ".github/workflows/release.yml"],
};

export const JOBS = {
	checks: { only: [""] },
	clippy: { only: RUST },
	"rust-linux": { only: RUST, matrix: { os: "ubuntu-22.04" } },
	"rust-macos": { only: RUST, matrix: { os: "macos-latest" } },
	"rust-windows": { only: RUST, matrix: { os: "windows-latest" } },
	android: {
		only: [...RUST, "android/", "icons/", "scripts/", "package.json"],
	},
	...Object.fromEntries(
		[
			"preview-darwin-x64",
			"preview-win32-x64",
			"preview-cli-darwin-x64",
			"preview-cli-win32-x64",
			"preview-android-arm64",
		].map((job) => [job, PREVIEW]),
	),
	flatpak: {
		only: [""],
		except: DOCS,
		also: [".github/workflows/flathub-check.yml"],
	},
	"codeql-javascript": {
		only: [""],
		pattern: CODEQL_FILES,
		matrix: { language: "javascript" },
	},
	"codeql-actions": {
		only: [""],
		pattern: CODEQL_FILES,
		matrix: { language: "actions" },
	},
};

export function selectInputs(
	files,
	{ only, except = [], also = [], pattern = /(?:)/ },
) {
	const everything = only.includes("");
	return files.filter(
		(file) =>
			matches(file, also) ||
			((everything || matches(file, only)) &&
				!matches(file, except) &&
				pattern.test(file)),
	);
}

export function markerName(job, digests, extra = []) {
	const selected = new Set(selectInputs([...digests.keys()], JOBS[job]));
	const inputs = [...digests].filter(([file]) => selected.has(file));
	return `passed-${job}-${combine(inputs, [job, ...extra]).slice(0, 40)}`;
}

// Anyone can upload an artifact from a fork, so only runs of this repository's own branches count
export function trustedPass(artifacts) {
	return artifacts.find(
		({ expired, workflow_run: run }) =>
			!expired && run && run.head_repository_id === run.repository_id,
	);
}

function api(path) {
	return JSON.parse(
		execFileSync(
			"gh",
			["api", `repos/${process.env.GITHUB_REPOSITORY}/actions/${path}`],
			{
				encoding: "utf8",
				maxBuffer: 1 << 28,
				stdio: ["ignore", "pipe", "inherit"],
			},
		),
	);
}

function lookUp(name) {
	return trustedPass(api(`artifacts?name=${name}&per_page=100`).artifacts);
}

// Pushing to a branch with an open pull request starts two runs with the same inputs
async function waitForPullRequestRun() {
	const workflow = basename(process.env.GITHUB_WORKFLOW_REF.split("@")[0]);
	const query = `head_sha=${process.env.GITHUB_SHA}&event=pull_request`;
	for (;;) {
		const active = api(
			`workflows/${workflow}/runs?${query}`,
		).workflow_runs.find(({ status }) => status !== "completed");
		if (!active) {
			return;
		}
		console.log(`Waiting for ${active.html_url}`);
		await sleep(15_000);
	}
}

async function main() {
	const [...jobs] = process.argv.slice(2);
	const unknown = jobs.filter((job) => !JOBS[job]);
	if (jobs.length === 0 || unknown.length > 0) {
		throw new Error(`Unknown jobs: ${unknown.join(", ") || "none given"}`);
	}
	const force = process.env.FORCE === "true";
	if (!force && process.env.GITHUB_EVENT_NAME === "push") {
		await waitForPullRequestRun();
	}
	const refresh = process.env.REFRESH_CACHES === "true";
	const extra = (process.env.EXTRA_INPUTS ?? "").split("\n").filter(Boolean);
	const digests = hashFiles(listFiles());
	const outputs = [];
	const matrix = [];
	const passed = [];
	const markers = {};
	for (const job of jobs) {
		const name = markerName(job, digests, extra);
		const pass = force ? undefined : lookUp(name);
		if (pass) {
			console.log(
				`${job}: same inputs passed in https://github.com/${process.env.GITHUB_REPOSITORY}/actions/runs/${pass.workflow_run.id}`,
			);
		} else {
			console.log(`${job}: has to run (${name})`);
		}
		const status = pass ? "passed" : "run";
		markers[job] = name;
		if (pass) {
			passed.push(job);
		}
		if (JOBS[job].matrix && (!pass || refresh)) {
			matrix.push({ job, marker: name, status, ...JOBS[job].matrix });
		}
		outputs.push(`${job}=${status}`, `${job}-marker=${name}`);
	}
	outputs.push(
		`matrix=${JSON.stringify(matrix)}`,
		`passed=${JSON.stringify(passed)}`,
		`markers=${JSON.stringify(markers)}`,
	);
	if (process.env.GITHUB_OUTPUT) {
		appendFileSync(process.env.GITHUB_OUTPUT, `${outputs.join("\n")}\n`);
	}
}

if (import.meta.url === pathToFileURL(resolve(process.argv[1] ?? "")).href) {
	await main();
}
