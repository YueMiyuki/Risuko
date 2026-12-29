#!/usr/bin/env node
import {
	mkdtempSync,
	readdirSync,
	readFileSync,
	rmSync,
	writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { isMain, run } from "./lib/run.mjs";

// latest.json names platforms the way the app's updater asks for them
const UPDATER_ASSET =
	/^Risuko_.+_(darwin|linux|win32)_(x64|arm64|ia32)\.(app\.tar\.gz|AppImage|setup\.exe)$/;
const SIGNED_ASSET =
	/^Risuko_.+\.(app\.tar\.gz|AppImage|setup\.exe|portable\.exe)$/;
const UPDATER_OS = { darwin: "darwin", linux: "linux", win32: "windows" };
const UPDATER_ARCH = { x64: "x86_64", arm64: "aarch64", ia32: "i686" };

export function decodeSecretKey(secret) {
	const raw = String(secret ?? "").trim();
	const key = raw.startsWith("untrusted comment:")
		? raw
		: Buffer.from(raw, "base64").toString("utf8").trim();
	if (!key.startsWith("untrusted comment:")) {
		throw new Error("Signing key is neither raw nor base64-encoded minisign");
	}
	return `${key.replace(/\r\n/g, "\n")}\n`;
}

export function encodeSignature(text) {
	const signature = String(text ?? "").trim();
	const lines = signature.split(/\r?\n/);
	if (
		lines.length < 4 ||
		!lines[0].startsWith("untrusted comment:") ||
		!lines[2].startsWith("trusted comment: ")
	) {
		throw new Error("Invalid minisign signature format");
	}
	return Buffer.from(signature, "utf8").toString("base64");
}

function sign(path, name, { keyPath, password, version }) {
	const raw = `${path}.raw.sig`;
	try {
		run(
			"minisign",
			[
				"-S",
				"-H",
				"-s",
				keyPath,
				"-m",
				path,
				"-t",
				`file:${name}\tversion:${version}`,
				"-x",
				raw,
			],
			{ input: `${password}\n` },
		);
		const signature = encodeSignature(readFileSync(raw, "utf8"));
		writeFileSync(`${path}.sig`, `${signature}\n`);
		return signature;
	} finally {
		rmSync(raw, { force: true });
	}
}

export function signReleaseAssets(dir, { secret, password, version, repo }) {
	if (!version || !repo) {
		throw new Error("VERSION and REPO are required");
	}
	const keyDir = mkdtempSync(join(tmpdir(), "risuko-minisign-"));
	const platforms = {};
	try {
		const keyPath = join(keyDir, "minisign.key");
		writeFileSync(keyPath, decodeSecretKey(secret), { mode: 0o600 });
		const names = readdirSync(dir).filter((name) => SIGNED_ASSET.test(name));
		for (const name of names.sort()) {
			const signature = sign(join(dir, name), name, {
				keyPath,
				password,
				version,
			});
			const [, os, arch] = name.match(UPDATER_ASSET) ?? [];
			if (os) {
				platforms[`${UPDATER_OS[os]}-${UPDATER_ARCH[arch]}`] = {
					signature,
					url: `https://github.com/${repo}/releases/download/v${version}/${name}`,
				};
			}
		}
	} finally {
		rmSync(keyDir, { recursive: true, force: true });
	}
	if (Object.keys(platforms).length === 0) {
		throw new Error(`No updater assets in ${dir}`);
	}
	return { version, notes: "", pub_date: new Date().toISOString(), platforms };
}

if (isMain(import.meta)) {
	const [dir, out = "latest.json"] = process.argv.slice(2);
	if (!dir) {
		console.error("Usage: sign-release-assets.mjs <assets-dir> [latest.json]");
		process.exit(2);
	}
	const manifest = signReleaseAssets(dir, {
		secret: process.env.MINISIGN_PRIVATE_KEY,
		password: process.env.MINISIGN_PASSWORD ?? "",
		version: process.env.VERSION,
		repo: process.env.REPO,
	});
	writeFileSync(out, `${JSON.stringify(manifest, null, 2)}\n`);
	console.log(`wrote ${out}: ${Object.keys(manifest.platforms).join(", ")}`);
}
