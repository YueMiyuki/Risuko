import { readdirSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";

export const ROOT = resolve(import.meta.dirname, "..", "..");

export function walkFiles(dir, { skipDirs = [] } = {}) {
	const entries = readdirSync(dir, { withFileTypes: true }).sort((a, b) =>
		a.name.localeCompare(b.name),
	);
	return entries.flatMap((entry) => {
		const path = join(dir, entry.name);
		if (entry.isDirectory()) {
			return skipDirs.includes(entry.name) ? [] : walkFiles(path, { skipDirs });
		}
		return entry.isFile() ? [path] : [];
	});
}

export function workspaceVersion(root = ROOT) {
	const toml = readFileSync(join(root, "crates", "Cargo.toml"), "utf8");
	const version = toml.match(
		/^\[workspace\.package\][\s\S]*?^version\s*=\s*"([^"]+)"/m,
	)?.[1];
	if (!version) {
		throw new Error("Could not read version from crates/Cargo.toml");
	}
	return version;
}

export function cargoTargetDir(root = ROOT, env = process.env) {
	const own = env.CARGO_TARGET_DIR?.trim();
	return own ? resolve(own) : join(root, "crates", "target");
}

export function escapeXml(value) {
	return String(value)
		.replaceAll("&", "&amp;")
		.replaceAll("<", "&lt;")
		.replaceAll(">", "&gt;");
}
