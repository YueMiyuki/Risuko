#!/usr/bin/env node
import { createHash } from "node:crypto";
import {
	chmodSync,
	copyFileSync,
	createReadStream,
	existsSync,
	mkdirSync,
	writeFileSync,
} from "node:fs";
import { basename, dirname, join } from "node:path";
import { pipeline } from "node:stream/promises";
import {
	cargoTargetDir,
	ROOT,
	walkFiles,
	workspaceVersion,
} from "./lib/repo.mjs";
import { isMain, run } from "./lib/run.mjs";

export const TARGETS = {
	"x86_64-apple-darwin": { os: "darwin", arch: "x64" },
	"aarch64-apple-darwin": { os: "darwin", arch: "arm64" },
	"x86_64-unknown-linux-gnu": { os: "linux", arch: "x64" },
	"aarch64-unknown-linux-gnu": { os: "linux", arch: "arm64" },
	"x86_64-pc-windows-msvc": { os: "win32", arch: "x64" },
	"i686-pc-windows-msvc": { os: "win32", arch: "ia32" },
	"armv7-linux-androideabi": { os: "android", arch: "arm", abi: "arm" },
	"aarch64-linux-android": { os: "android", arch: "arm64", abi: "arm64" },
	"i686-linux-android": { os: "android", arch: "x86", abi: "x86" },
	"x86_64-linux-android": { os: "android", arch: "x64", abi: "x86_64" },
};

function platformOf(target) {
	const platform = TARGETS[target];
	if (!platform) {
		throw new Error(`Unsupported release target: ${target}`);
	}
	return platform;
}

function onlyFile(dir, suffix) {
	const found = existsSync(dir)
		? walkFiles(dir).filter((path) => path.endsWith(suffix))
		: [];
	if (found.length !== 1) {
		throw new Error(
			`Expected exactly one *${suffix} in ${dir}; found ${found.join(", ") || "none"}`,
		);
	}
	return found[0];
}

async function writeChecksum(path) {
	const hash = createHash("sha256");
	await pipeline(createReadStream(path), hash);
	writeFileSync(`${path}.sha256`, `${hash.digest("hex")}  ${basename(path)}\n`);
}

function copyTo(source, dir, name) {
	mkdirSync(dir, { recursive: true });
	const destination = join(dir, name);
	copyFileSync(source, destination);
	return destination;
}

function desktopAssets({ os, profileDir, isRelease }) {
	const bundle = join(profileDir, "bundle");
	const found = (dir, suffix, extension = suffix.slice(1)) => ({
		source: onlyFile(join(bundle, dir), suffix),
		extension,
	});
	if (os === "darwin") {
		return [
			found("macos", ".app.tar.gz"),
			...(isRelease ? [found("dmg", ".dmg")] : []),
		];
	}
	if (os === "linux") {
		return [found("appimage", ".AppImage")];
	}
	return [
		found("nsis", "-setup.exe", "setup.exe"),
		{ source: join(profileDir, "Risuko.exe"), extension: "portable.exe" },
	];
}

function cliArchive({ os, arch, profileDir, out, root }) {
	const binary = join(profileDir, os === "win32" ? "risuko.exe" : "risuko");
	const name = `risuko-cli-${os}-${arch}.${os === "win32" ? "zip" : "tar.gz"}`;
	const archive = join(out, name);
	mkdirSync(out, { recursive: true });
	if (os === "win32") {
		const quoted = [binary, join(root, "LICENSE")]
			.map((path) => `'${path}'`)
			.join(",");
		run("pwsh", [
			"-NoProfile",
			"-Command",
			`Compress-Archive -Path ${quoted} -DestinationPath '${archive}'`,
		]);
	} else {
		chmodSync(binary, 0o755);
		run(
			"tar",
			[
				"czf",
				archive,
				"-C",
				dirname(binary),
				basename(binary),
				"-C",
				root,
				"LICENSE",
			],
			{ env: { ...process.env, GZIP: "-9" } },
		);
	}
	return { archive, binary };
}

function linuxCliPackages({ arch, binary, version, root }) {
	copyTo(binary, join(root, "nfpm-staging"), "risuko-cli");
	chmodSync(join(root, "nfpm-staging", "risuko-cli"), 0o755);
	const packages = join(root, "dist", "linux-packages");
	mkdirSync(packages, { recursive: true });
	for (const packager of ["deb", "rpm"]) {
		run(
			"nfpm",
			[
				"package",
				"--config",
				"crates/risuko-cli/nfpm.yaml",
				"--packager",
				packager,
				"--target",
				`${packages}/`,
			],
			{
				cwd: root,
				env: {
					...process.env,
					VERSION: version,
					NFPM_ARCH: arch === "arm64" ? "arm64" : "amd64",
				},
			},
		);
	}
}

export async function packageReleaseAssets({
	kind,
	target,
	profile = "release",
	isRelease = false,
	isPreview = false,
	root = ROOT,
	targetDir = cargoTargetDir(root),
}) {
	const platform = platformOf(target);
	const { os, arch, abi } = platform;
	const version = workspaceVersion(root);
	const profileDir = join(targetDir, target, profile);
	const out = join(root, "dist", "release");
	const named = (extension, label = arch) =>
		`Risuko_${version}_${os}_${label}.${extension}`;
	const assets = [];

	if (kind === "desktop") {
		for (const { source, extension } of desktopAssets({
			os,
			profileDir,
			isRelease,
		})) {
			assets.push(copyTo(source, out, named(extension)));
		}
		if (os === "linux" && isRelease) {
			for (const extension of ["deb", "rpm"]) {
				copyTo(
					onlyFile(join(profileDir, "bundle", extension), `.${extension}`),
					join(root, "dist", "linux-packages"),
					named(extension),
				);
			}
		}
	} else if (kind === "cli") {
		const { archive, binary } = cliArchive({
			...platform,
			profileDir,
			out,
			root,
		});
		assets.push(archive);
		if (os === "linux" && isRelease) {
			linuxCliPackages({ arch, binary, version, root });
		}
	} else if (kind === "apk") {
		const apk = join(
			root,
			"android/app/build/outputs/apk",
			abi,
			"release",
			`app-${abi}-release.apk`,
		);
		const suffix = isPreview ? "-preview" : "";
		assets.push(copyTo(apk, out, named("apk", `${arch}${suffix}`)));
	} else {
		throw new Error(`Unknown asset kind: ${kind}`);
	}

	for (const asset of assets) {
		await writeChecksum(asset);
	}
	return assets.map((asset) => basename(asset));
}

function parseArgs([kind, target, ...rest]) {
	if (!target) {
		console.error(
			"Usage: node scripts/package-release-assets.mjs <desktop|cli|apk> <rust-target> [--profile <name>] [--release] [--preview]",
		);
		process.exit(2);
	}
	const options = { kind, target };
	for (let i = 0; i < rest.length; i += 1) {
		if (rest[i] === "--profile" && rest[i + 1]) {
			options.profile = rest[++i];
		} else if (rest[i] === "--release") {
			options.isRelease = true;
		} else if (rest[i] === "--preview") {
			options.isPreview = true;
		} else {
			throw new Error(`Unknown argument: ${rest[i]}`);
		}
	}
	return options;
}

if (isMain(import.meta)) {
	const options = parseArgs(process.argv.slice(2));
	for (const name of await packageReleaseAssets(options)) {
		console.log(`packaged: ${name}`);
	}
}
