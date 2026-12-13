#!/usr/bin/env node
import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

export function signingIdentity(env = process.env) {
	return (env.APPLE_SIGNING_IDENTITY ?? "").trim();
}

export function notaryCredentialArgs(env = process.env) {
	const profile = (env.APPLE_NOTARY_PROFILE ?? "").trim();
	if (profile) {
		return ["--keychain-profile", profile];
	}
	const keyPath = (env.APPLE_API_KEY_PATH ?? "").trim();
	const keyId = (env.APPLE_API_KEY_ID ?? "").trim();
	const issuer = (env.APPLE_API_ISSUER ?? "").trim();
	if (keyPath && keyId && issuer) {
		return ["--key", keyPath, "--key-id", keyId, "--issuer", issuer];
	}
	return null;
}

export function isDiskImage(path) {
	return path.toLowerCase().endsWith(".dmg");
}

export function isStapleable(path) {
	return /\.(app|dmg|pkg)\/?$/i.test(path);
}

export function codesignArgs(path, identity) {
	if (!identity) {
		return ["--force", "--deep", "--sign", "-", path];
	}
	const runtime = isDiskImage(path) ? [] : ["--options", "runtime"];
	return ["--force", ...runtime, "--timestamp", "--sign", identity, path];
}

function tryParseJson(text) {
	try {
		return JSON.parse(text);
	} catch {
		return null;
	}
}

export function parseNotaryResult(output) {
	const text = String(output ?? "").trim();
	const candidates = [text, ...text.split(/\r?\n/).reverse()];
	for (const candidate of candidates) {
		const parsed = tryParseJson(candidate.trim());
		if (parsed && typeof parsed.status === "string") {
			return { id: String(parsed.id ?? ""), status: parsed.status };
		}
	}
	return { id: "", status: "" };
}

function run(cmd, args) {
	const res = spawnSync(cmd, args, { stdio: "inherit" });
	if (res.error) {
		throw res.error;
	}
	if (res.status !== 0) {
		throw new Error(`${cmd} ${args[0]} exited with status ${res.status}`);
	}
}

export function notarize(path, credentials) {
	const workDir = mkdtempSync(join(tmpdir(), "risuko-notary-"));
	try {
		let upload = path;
		if (!/\.(dmg|pkg|zip)$/i.test(path)) {
			upload = join(workDir, `${basename(path)}.zip`);
			run("ditto", ["-c", "-k", "--keepParent", path, upload]);
		}
		const res = spawnSync(
			"xcrun",
			[
				"notarytool",
				"submit",
				upload,
				...credentials,
				"--wait",
				"--output-format",
				"json",
			],
			{ stdio: ["ignore", "pipe", "inherit"], encoding: "utf8" },
		);
		if (res.error) {
			throw res.error;
		}
		const { id, status } = parseNotaryResult(res.stdout);
		console.log(
			`Notarization of ${basename(path)}: ${status || "no result"}${id ? ` (${id})` : ""}`,
		);
		if (status !== "Accepted") {
			if (id) {
				spawnSync("xcrun", ["notarytool", "log", id, ...credentials], {
					stdio: "inherit",
				});
			}
			throw new Error(
				`Notarization of ${basename(path)} failed: ${status || `notarytool exited with status ${res.status}`}`,
			);
		}
	} finally {
		rmSync(workDir, { recursive: true, force: true });
	}
}

export function staple(path, { attempts = 5, delaySeconds = 15 } = {}) {
	for (let attempt = 1; ; attempt += 1) {
		const res = spawnSync("xcrun", ["stapler", "staple", path], {
			stdio: "inherit",
		});
		if (res.error) {
			throw res.error;
		}
		if (res.status === 0) {
			break;
		}
		if (attempt >= attempts) {
			throw new Error(
				`stapler could not staple ${basename(path)} after ${attempts} attempts`,
			);
		}
		spawnSync("sleep", [String(delaySeconds)]);
	}
	run("xcrun", ["stapler", "validate", path]);
}

export function signForDistribution(path, env = process.env) {
	const identity = signingIdentity(env);
	if (!identity) {
		if (!isDiskImage(path)) {
			run("codesign", codesignArgs(path, ""));
		}
		return { signed: false, notarized: false };
	}
	run("codesign", codesignArgs(path, identity));
	run("codesign", ["--verify", "--strict", "--verbose=2", path]);
	const credentials = notaryCredentialArgs(env);
	if (!credentials) {
		return { signed: true, notarized: false };
	}
	notarize(path, credentials);
	if (isStapleable(path)) {
		staple(path);
	}
	return { signed: true, notarized: true };
}

function main(argv) {
	if (argv.length !== 1) {
		console.error("Usage: node scripts/macos-sign.mjs <path>");
		process.exitCode = 2;
		return;
	}
	if (!signingIdentity() || !notaryCredentialArgs()) {
		throw new Error(
			"APPLE_SIGNING_IDENTITY and notarization credentials (APPLE_NOTARY_PROFILE, or APPLE_API_KEY_PATH, APPLE_API_KEY_ID and APPLE_API_ISSUER) are required",
		);
	}
	signForDistribution(resolve(argv[0]));
}

if (
	process.argv[1] &&
	import.meta.url === pathToFileURL(resolve(process.argv[1])).href
) {
	main(process.argv.slice(2));
}
