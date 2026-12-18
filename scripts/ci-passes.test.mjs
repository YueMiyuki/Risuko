import assert from "node:assert/strict";
import test from "node:test";
import { JOBS, markerName, trustedPass } from "./ci-passes.mjs";

const FILES = {
	".cargo/config.toml": "1",
	".github/actions/setup-rust-cache/action.yml": "1",
	".github/workflows/ci.yml": "1",
	".github/workflows/codeql-analysis.yml": "1",
	".github/workflows/flathub-check.yml": "1",
	".github/workflows/release.yml": "1",
	"README.md": "1",
	"android/app/src/main/Main.kt": "1",
	"crates/Cargo.lock": "1",
	"crates/risuko-engine/src/lib.rs": "1",
	"package.json": "1",
	"scripts/check-locales.mjs": "1",
	"src/shared/locales/en-US/app.json": "1",
	"static/logo.svg": "1",
};

function changedJobs(file) {
	const before = new Map(Object.entries(FILES));
	const after = new Map(Object.entries({ ...FILES, [file]: "2" }));
	return Object.keys(JOBS)
		.filter((job) => markerName(job, before) !== markerName(job, after))
		.map((job) => job.replace(/^preview-.*/, "preview"))
		.filter((job, at, jobs) => jobs.indexOf(job) === at)
		.sort();
}

const RUST = ["clippy", "rust-linux", "rust-macos", "rust-windows"];
const BUILDS = ["android", "flatpak", "preview"];
const CODEQL = ["codeql-actions", "codeql-javascript"];

test("code, the lockfile, locales and cargo settings run every Rust job", () => {
	for (const file of [
		".cargo/config.toml",
		"crates/Cargo.lock",
		"crates/risuko-engine/src/lib.rs",
		"static/logo.svg",
	]) {
		assert.deepEqual(
			changedJobs(file),
			["checks", ...RUST, ...BUILDS].sort(),
			file,
		);
	}
	assert.deepEqual(
		changedJobs("src/shared/locales/en-US/app.json"),
		["checks", ...RUST, ...BUILDS, ...CODEQL].sort(),
	);
});

test("a workflow runs the jobs it defines", () => {
	assert.deepEqual(
		changedJobs(".github/workflows/ci.yml"),
		["android", "checks", ...RUST, ...CODEQL].sort(),
	);
	assert.deepEqual(
		changedJobs(".github/workflows/release.yml"),
		["checks", "preview", ...CODEQL].sort(),
	);
	assert.deepEqual(
		changedJobs(".github/workflows/flathub-check.yml"),
		["checks", "flatpak", ...CODEQL].sort(),
	);
	assert.deepEqual(
		changedJobs(".github/workflows/codeql-analysis.yml"),
		["checks", ...CODEQL].sort(),
	);
});

test("an action runs every job that could use it", () => {
	assert.deepEqual(
		changedJobs(".github/actions/setup-rust-cache/action.yml"),
		["android", "checks", "preview", ...RUST, ...CODEQL].sort(),
	);
});

test("documentation runs only the checks", () => {
	assert.deepEqual(changedJobs("README.md"), ["checks"]);
});

test("every job separates its marker from the others", () => {
	const digests = new Map(Object.entries(FILES));
	const names = Object.keys(JOBS).map((job) => markerName(job, digests));
	assert.equal(new Set(names).size, names.length);
	for (const name of names) {
		assert.match(name, /^passed-[a-z0-9-]+-[0-9a-f]{40}$/);
	}
	assert.notEqual(
		markerName("flatpak", digests, ["manifest 1"]),
		markerName("flatpak", digests, ["manifest 2"]),
	);
});

test("trusts only live artifacts from this repository's own branches", () => {
	const own = {
		expired: false,
		workflow_run: { id: 1, repository_id: 7, head_repository_id: 7 },
	};
	const fork = {
		expired: false,
		workflow_run: { id: 2, repository_id: 7, head_repository_id: 8 },
	};
	assert.equal(trustedPass([fork, own]), own);
	assert.equal(trustedPass([fork]), undefined);
	assert.equal(trustedPass([{ ...own, expired: true }]), undefined);
	assert.equal(
		trustedPass([{ expired: false, workflow_run: null }]),
		undefined,
	);
	assert.equal(trustedPass([]), undefined);
});
