#!/usr/bin/env node
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { dirname, join, normalize, relative, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { walkFiles } from "./walk-files.mjs";

const ROOT = resolve(import.meta.dirname, "..");

const DOC_COMMENT_ALLOWLIST = new Set([
	"crates/risuko-cli/src/args.rs",
	"crates/risuko-cli/src/config.rs",
	"crates/risuko-cli/src/main.rs",
	"crates/risuko-cli/src/torrent.rs",
	"crates/src/cli.rs",
	"crates/risuko-napi/src/lib.rs",
]);

const SKIP_DIRS = ["target", "node_modules", ".gradle", "build", ".kotlin"];

function toPosix(path) {
	return path.replaceAll("\\", "/");
}

function sectionBody(toml, header) {
	const lines = toml.split(/\r?\n/);
	const start = lines.findIndex((line) => line.trim() === header);
	if (start === -1) {
		return null;
	}
	const body = [];
	for (let i = start + 1; i < lines.length; i++) {
		const trimmed = lines[i].trim();
		if (trimmed.startsWith("[")) {
			break;
		}
		body.push(trimmed);
	}
	return body;
}

export function checkReleaseProfile(cargoToml) {
	const failures = [];
	const body = sectionBody(cargoToml, "[profile.release]");
	if (!body) {
		return ["crates/Cargo.toml: missing [profile.release] section"];
	}
	const hasFatLto = body.some((line) => /^lto\s*=\s*(true|"fat")$/.test(line));
	if (!hasFatLto) {
		failures.push(
			'crates/Cargo.toml: [profile.release] must set lto = true or lto = "fat"',
		);
	}
	const hasSingleCgu = body.some((line) =>
		/^codegen-units\s*=\s*1$/.test(line),
	);
	if (!hasSingleCgu) {
		failures.push(
			"crates/Cargo.toml: [profile.release] must set codegen-units = 1",
		);
	}
	return failures;
}

export function checkWorkflowYamlComments(files) {
	const failures = [];
	for (const { path, content } of files) {
		const lines = content.split(/\r?\n/);
		for (let i = 0; i < lines.length; i++) {
			if (lines[i].trimStart().startsWith("#")) {
				failures.push(
					`${path}:${i + 1}: workflow YAML must not contain comments`,
				);
			}
		}
	}
	return failures;
}

export function checkCiNoContinueOnError(
	ciYaml,
	path = ".github/workflows/ci.yml",
) {
	const failures = [];
	const lines = ciYaml.split(/\r?\n/);
	for (let i = 0; i < lines.length; i++) {
		if (/^\s*continue-on-error\s*:\s*true\b/.test(lines[i])) {
			failures.push(
				`${path}:${i + 1}: CI jobs must not set continue-on-error: true`,
			);
		}
	}
	return failures;
}

export function checkRustToolchainPins(entries) {
	const pins = new Map();
	const pattern = /\bnightly-\d{4}-\d{2}-\d{2}\b/g;
	for (const { path, content } of entries) {
		for (const match of content.matchAll(pattern)) {
			const pin = match[0];
			const list = pins.get(pin) ?? [];
			list.push(path);
			pins.set(pin, list);
		}
	}
	if (pins.size === 0) {
		return [
			"No pinned nightly Rust toolchain found across workflows and READMEs",
		];
	}
	if (pins.size > 1) {
		const summary = [...pins.entries()]
			.map(([pin, paths]) => `${pin} (${[...new Set(paths)].join(", ")})`)
			.join("; ");
		return [`Rust nightly toolchain pins disagree: ${summary}`];
	}
	return [];
}

export function checkCodeComments(
	files,
	{ docCommentAllowlist = DOC_COMMENT_ALLOWLIST } = {},
) {
	const failures = [];
	for (const { path, content } of files) {
		const normalized = toPosix(path);
		const isRust = normalized.endsWith(".rs");
		const allowDocs = isRust && docCommentAllowlist.has(normalized);
		const lines = content.split(/\r?\n/);
		for (let i = 0; i < lines.length; i++) {
			const trimmed = lines[i].trim();
			if (isRust && (trimmed.startsWith("///") || trimmed.startsWith("//!"))) {
				if (!allowDocs) {
					failures.push(
						`${normalized}:${i + 1}: doc comments are only allowed in clap CLI and #[napi] files`,
					);
				}
				continue;
			}
			if (trimmed.startsWith("/*") && !/^\/\*\s*biome-ignore\b/.test(trimmed)) {
				failures.push(`${normalized}:${i + 1}: block comments are not allowed`);
				continue;
			}
			if (
				trimmed.startsWith("//") &&
				trimmed.endsWith(".") &&
				!trimmed.endsWith("...")
			) {
				failures.push(
					`${normalized}:${i + 1}: comments must not end with a full stop`,
				);
			}
		}
	}
	return failures;
}

export function checkLocaleRegistryParity(localeDirs, i18nRustSource) {
	const start = i18nRustSource.indexOf("pub const AVAILABLE_LOCALES");
	if (start === -1) {
		return ["crates/risuko-core/src/i18n.rs: AVAILABLE_LOCALES not found"];
	}
	const end = i18nRustSource.indexOf("];", start);
	if (end === -1) {
		return [
			"crates/risuko-core/src/i18n.rs: AVAILABLE_LOCALES terminator not found",
		];
	}
	const block = i18nRustSource.slice(start, end);
	const registered = [...block.matchAll(/\btag:\s*"([^"]+)"/g)]
		.map((m) => m[1])
		.sort();
	const onDisk = [...localeDirs].sort();
	const registeredSet = new Set(registered);
	const onDiskSet = new Set(onDisk);
	const failures = [];
	for (const tag of onDisk) {
		if (!registeredSet.has(tag)) {
			failures.push(
				`src/shared/locales/${tag}: missing from AVAILABLE_LOCALES in crates/risuko-core/src/i18n.rs`,
			);
		}
	}
	for (const tag of registered) {
		if (!onDiskSet.has(tag)) {
			failures.push(
				`AVAILABLE_LOCALES contains "${tag}" but src/shared/locales/${tag} does not exist`,
			);
		}
	}
	return failures;
}

export function checkMarkdownLinks(docFiles, rootDir = ROOT) {
	const failures = [];
	const linkPattern = /\[[^\]]*\]\(([^)\s]+)(?:\s+"[^"]*")?\)/g;
	const imgPattern = /<img\b[^>]*\bsrc="([^"]+)"/g;
	for (const relPath of docFiles) {
		const fullPath = resolve(rootDir, relPath);
		const lines = readFileSync(fullPath, "utf8").split(/\r?\n/);
		const baseDir = dirname(fullPath);
		let inFence = false;
		for (let i = 0; i < lines.length; i++) {
			const line = lines[i];
			if (/^\s*```/.test(line)) {
				inFence = !inFence;
				continue;
			}
			if (inFence) {
				continue;
			}
			const targets = [
				...[...line.matchAll(linkPattern)].map((m) => m[1]),
				...[...line.matchAll(imgPattern)].map((m) => m[1]),
			];
			for (const raw of targets) {
				if (
					raw.startsWith("http://") ||
					raw.startsWith("https://") ||
					raw.startsWith("mailto:") ||
					raw.startsWith("#")
				) {
					continue;
				}
				const pathPart = raw.split("#")[0];
				if (!pathPart) {
					continue;
				}
				const resolved = normalize(resolve(baseDir, pathPart));
				if (!existsSync(resolved)) {
					failures.push(`${toPosix(relPath)}:${i + 1}: broken link "${raw}"`);
				}
			}
		}
	}
	return failures;
}

function collectFiles(rootDir, subdirs, extensions) {
	const out = [];
	for (const subdir of subdirs) {
		const full = join(rootDir, subdir);
		if (!existsSync(full)) {
			continue;
		}
		for (const file of walkFiles(full, { skipDirs: SKIP_DIRS })) {
			if (extensions.some((ext) => file.endsWith(ext))) {
				out.push({
					path: toPosix(relative(rootDir, file)),
					content: readFileSync(file, "utf8"),
				});
			}
		}
	}
	return out;
}

export function checkRepository(rootDir = ROOT) {
	const cargoToml = readFileSync(join(rootDir, "crates", "Cargo.toml"), "utf8");
	const ciYaml = readFileSync(
		join(rootDir, ".github", "workflows", "ci.yml"),
		"utf8",
	);
	const workflowFiles = collectFiles(
		rootDir,
		[join(".github", "workflows"), join(".github", "actions")],
		[".yml", ".yaml"],
	);
	const pinEntries = [
		...workflowFiles,
		{
			path: "README.md",
			content: readFileSync(join(rootDir, "README.md"), "utf8"),
		},
		{
			path: "README-CN.md",
			content: readFileSync(join(rootDir, "README-CN.md"), "utf8"),
		},
	];
	const codeFiles = [
		...collectFiles(rootDir, ["crates"], [".rs"]),
		...collectFiles(rootDir, ["scripts"], [".mjs", ".js"]),
		...collectFiles(rootDir, ["packages"], [".mjs", ".js"]),
		...collectFiles(rootDir, ["android"], [".kt", ".kts"]),
	];
	const localeDirs = readdirSync(join(rootDir, "src", "shared", "locales"), {
		withFileTypes: true,
	})
		.filter((entry) => entry.isDirectory())
		.map((entry) => entry.name);
	const i18nSource = readFileSync(
		join(rootDir, "crates", "risuko-core", "src", "i18n.rs"),
		"utf8",
	);
	const docFiles = [
		"AGENTS.md",
		"README.md",
		"README-CN.md",
		...collectFiles(rootDir, ["docs", ".github"], [".md"]).map((f) => f.path),
	];

	return [
		...checkReleaseProfile(cargoToml),
		...checkWorkflowYamlComments(workflowFiles),
		...checkCiNoContinueOnError(ciYaml),
		...checkRustToolchainPins(pinEntries),
		...checkCodeComments(codeFiles),
		...checkLocaleRegistryParity(localeDirs, i18nSource),
		...checkMarkdownLinks(docFiles, rootDir),
	];
}

function main() {
	const failures = checkRepository(ROOT);
	if (failures.length === 0) {
		console.log("Repo invariants OK");
		return;
	}
	for (const failure of failures) {
		console.error(failure);
	}
	process.exitCode = 1;
}

if (import.meta.url === pathToFileURL(resolve(process.argv[1] ?? "")).href) {
	main();
}
