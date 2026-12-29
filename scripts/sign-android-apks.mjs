#!/usr/bin/env node
import {
	existsSync,
	mkdtempSync,
	readdirSync,
	rmSync,
	writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { basename, join } from "node:path";
import { ROOT, walkFiles } from "./lib/repo.mjs";
import { run } from "./lib/run.mjs";

const APK_ROOT = join(ROOT, "android", "app", "build", "outputs", "apk");

function requireEnv(name) {
	const value = process.env[name];
	if (!value) {
		throw new Error(`${name} is required`);
	}
	return value;
}

function findBuildTool(name) {
	const explicit = process.env[`${name.toUpperCase()}_PATH`];
	if (explicit) {
		return explicit;
	}
	const sdk = process.env.ANDROID_HOME || process.env.ANDROID_SDK_ROOT;
	if (!sdk) {
		throw new Error(
			"ANDROID_HOME or ANDROID_SDK_ROOT is required to locate Android build tools",
		);
	}
	const root = join(sdk, "build-tools");
	const names =
		process.platform === "win32" ? [`${name}.exe`, `${name}.bat`] : [name];
	const newestFirst = existsSync(root)
		? readdirSync(root).sort((a, b) =>
				b.localeCompare(a, "en", { numeric: true }),
			)
		: [];
	const found = newestFirst
		.flatMap((version) => names.map((file) => join(root, version, file)))
		.find((path) => existsSync(path));
	if (!found) {
		throw new Error(`${name} not found under ${root}`);
	}
	return found;
}

function findApks(isDebug) {
	const pattern = isDebug ? /-debug\.apk$/ : /-unsigned\.apk$/;
	const apks = existsSync(APK_ROOT)
		? walkFiles(APK_ROOT).filter((path) => pattern.test(basename(path)))
		: [];
	if (apks.length === 0) {
		throw new Error(
			`No ${isDebug ? "debug" : "unsigned release"} APKs found under ${APK_ROOT}`,
		);
	}
	return apks;
}

function openKeystore() {
	const path = process.env.ANDROID_SIGNING_KEYSTORE_PATH;
	if (path) {
		return { path, close: () => {} };
	}
	const encoded = requireEnv("ANDROID_SIGNING_KEYSTORE_BASE64");
	const dir = mkdtempSync(join(tmpdir(), "risuko-android-signing-"));
	const file = join(dir, "release.keystore");
	writeFileSync(file, Buffer.from(encoded, "base64"), { mode: 0o600 });
	return {
		path: file,
		close: () => rmSync(dir, { recursive: true, force: true }),
	};
}

function main() {
	const envFile = join(ROOT, ".env");
	if (existsSync(envFile)) {
		process.loadEnvFile(envFile);
	}
	const storePassword = requireEnv("ANDROID_SIGNING_KEYSTORE_PASSWORD");
	const alias = requireEnv("ANDROID_SIGNING_KEY_ALIAS");
	process.env.ANDROID_SIGNING_KEY_PASSWORD ||= storePassword;

	const apksigner = findBuildTool("apksigner");
	const zipalign = findBuildTool("zipalign");
	const apks = findApks(process.argv.includes("--debug"));
	const keystore = openKeystore();
	try {
		for (const input of apks) {
			const output = input.replace(/-unsigned\.apk$/, ".apk");
			const aligned = input.replace(/\.apk$/, "-aligned.apk");
			run(zipalign, ["-f", "-p", "4", input, aligned]);
			run(apksigner, [
				"sign",
				"--ks",
				keystore.path,
				"--ks-key-alias",
				alias,
				"--ks-pass",
				"env:ANDROID_SIGNING_KEYSTORE_PASSWORD",
				"--key-pass",
				"env:ANDROID_SIGNING_KEY_PASSWORD",
				"--out",
				output,
				aligned,
			]);
			run(apksigner, ["verify", "--verbose", "--print-certs", output]);
			rmSync(aligned, { force: true });
			console.log(`signed: ${output}`);
		}
	} finally {
		keystore.close();
	}
}

main();
