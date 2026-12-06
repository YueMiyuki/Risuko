import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import {
	checkCiNoContinueOnError,
	checkCodeComments,
	checkLocaleRegistryParity,
	checkMarkdownLinks,
	checkReleaseProfile,
	checkRepository,
	checkRustToolchainPins,
	checkWorkflowYamlComments,
} from "./check-repo-invariants.mjs";

test("release profile requires fat LTO and one codegen unit", () => {
	assert.deepEqual(
		checkReleaseProfile(
			"[profile.release]\nlto = true\ncodegen-units = 1\n[profile.dev]\n",
		),
		[],
	);
	assert.deepEqual(
		checkReleaseProfile('[profile.release]\nlto = "fat"\ncodegen-units = 1\n'),
		[],
	);
	assert.equal(
		checkReleaseProfile('[profile.release]\nlto = "thin"\ncodegen-units = 16\n')
			.length,
		2,
	);
	assert.equal(checkReleaseProfile("[package]\nname = 'x'\n").length, 1);
});

test("workflow YAML rejects comment lines", () => {
	assert.deepEqual(
		checkWorkflowYamlComments([
			{ path: ".github/workflows/ci.yml", content: "name: CI\non: push\n" },
		]),
		[],
	);
	const failures = checkWorkflowYamlComments([
		{
			path: ".github/workflows/ci.yml",
			content: "name: CI\n  # explanatory note\non: push\n",
		},
	]);
	assert.equal(failures.length, 1);
	assert.match(failures[0], /ci\.yml:2/);
});

test("CI rejects continue-on-error: true", () => {
	assert.deepEqual(checkCiNoContinueOnError("jobs:\n  rust:\n"), []);
	assert.equal(
		checkCiNoContinueOnError("jobs:\n  rust:\n    continue-on-error: true\n")
			.length,
		1,
	);
});

test("Rust nightly toolchain pins must match across files", () => {
	assert.deepEqual(
		checkRustToolchainPins([
			{ path: "ci.yml", content: "toolchain: nightly-2026-10-22" },
			{ path: "README.md", content: "uses `nightly-2026-10-22`" },
		]),
		[],
	);
	assert.equal(
		checkRustToolchainPins([
			{ path: "ci.yml", content: "toolchain: nightly-2026-10-22" },
			{ path: "README.md", content: "uses `nightly-2026-11-01`" },
		]).length,
		1,
	);
	assert.equal(
		checkRustToolchainPins([{ path: "ci.yml", content: "toolchain: stable" }])
			.length,
		1,
	);
});

test("code comments enforce doc-comment allowlist, no block comments, and no trailing period", () => {
	assert.deepEqual(
		checkCodeComments([
			{
				path: "crates/risuko-cli/src/args.rs",
				content: "/// CLI help text\npub struct Args {}\n",
			},
			{
				path: "crates/risuko-engine/src/lib.rs",
				content: "// SAFETY: invariant holds\n// keep trailing ellipsis...\n",
			},
		]),
		[],
	);
	const failures = checkCodeComments([
		{
			path: "crates/risuko-engine/src/lib.rs",
			content:
				"/// Disallowed doc comment\n/* block */\n// ends with period.\n",
		},
	]);
	assert.equal(failures.length, 3);
});

test("locale directories match AVAILABLE_LOCALES in i18n.rs", () => {
	const src = `pub const AVAILABLE_LOCALES: &[LocaleOption] = &[
		LocaleOption { tag: "en-US", native_label: "English" },
		LocaleOption { tag: "zh-CN", native_label: "简体中文" },
	];`;
	assert.deepEqual(checkLocaleRegistryParity(["en-US", "zh-CN"], src), []);
	assert.equal(checkLocaleRegistryParity(["en-US", "fr"], src).length, 2);
});

test("markdown link checker validates relative paths and ignores fences and external URLs", () => {
	const dir = mkdtempSync(join(tmpdir(), "risuko-links-"));
	try {
		mkdirSync(join(dir, "docs"), { recursive: true });
		writeFileSync(join(dir, "docs", "ok.md"), "# ok\n");
		writeFileSync(
			join(dir, "README.md"),
			[
				"[ok](./docs/ok.md#top)",
				"[ext](https://example.com/x)",
				"```md",
				"[ignored](./missing-in-fence.md)",
				"```",
				"[broken](./docs/missing.md)",
			].join("\n"),
		);
		const failures = checkMarkdownLinks(["README.md"], dir);
		assert.equal(failures.length, 1);
		assert.match(failures[0], /README\.md:6/);
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});

test("real repository satisfies all invariants", () => {
	assert.deepEqual(checkRepository(), []);
});
