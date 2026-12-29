import {
	chmodSync,
	copyFileSync,
	cpSync,
	existsSync,
	mkdirSync,
	readFileSync,
	rmSync,
	writeFileSync,
} from "node:fs";
import { dirname, join } from "node:path";
import { run, which } from "../lib/run.mjs";

const DESKTOP_FILE = "app.risuko.Risuko.desktop";
const METAINFO_FILE = "app.risuko.Risuko.metainfo.xml";

const ICONS = [
	["32x32.png", "32x32"],
	["64x64.png", "64x64"],
	["128x128.png", "128x128"],
	["128x128@2x.png", "256x256"],
	["icon.svg", "scalable"],
];

const APP_RUN = `#!/bin/sh
HERE="$(dirname "$(readlink -f "$0")")"
exec "$HERE/usr/bin/risuko" "$@"
`;

function copyIfPresent(source, destination) {
	if (existsSync(source)) {
		mkdirSync(dirname(destination), { recursive: true });
		copyFileSync(source, destination);
	}
}

function stageTree(root, binaryPath, stageDir) {
	const binary = join(stageDir, "usr", "bin", "risuko");
	mkdirSync(dirname(binary), { recursive: true });
	copyFileSync(binaryPath, binary);
	chmodSync(binary, 0o755);

	const share = join(stageDir, "usr", "share");
	const sources = join(root, "crates", "linux");
	copyIfPresent(
		join(sources, DESKTOP_FILE),
		join(share, "applications", DESKTOP_FILE),
	);
	copyIfPresent(
		join(sources, METAINFO_FILE),
		join(share, "metainfo", METAINFO_FILE),
	);
	for (const [file, size] of ICONS) {
		const extension = file.endsWith(".svg") ? "svg" : "png";
		copyIfPresent(
			join(root, "crates", "icons", file),
			join(
				share,
				"icons",
				"hicolor",
				size,
				"apps",
				`app.risuko.Risuko.${extension}`,
			),
		);
	}
}

function makeAppDir(root, stageDir, appDir) {
	rmSync(appDir, { recursive: true, force: true });
	cpSync(stageDir, appDir, { recursive: true });
	writeFileSync(join(appDir, "AppRun"), APP_RUN);
	chmodSync(join(appDir, "AppRun"), 0o755);
	copyIfPresent(
		join(root, "LICENSE"),
		join(appDir, "usr", "share", "licenses", "risuko", "LICENSE"),
	);
	copyIfPresent(
		join(root, "crates", "linux", DESKTOP_FILE),
		join(appDir, DESKTOP_FILE),
	);
	copyIfPresent(
		join(root, "crates", "icons", "128x128.png"),
		join(appDir, "app.risuko.Risuko.png"),
	);
}

export function renderNfpmConfig(template, vars) {
	return String(template).replace(/\$\{([A-Z0-9_]+)\}/g, (match, key) =>
		Object.hasOwn(vars, key) ? String(vars[key]) : match,
	);
}

function emptyDir(dir) {
	rmSync(dir, { recursive: true, force: true });
	mkdirSync(dir, { recursive: true });
	return dir;
}

function buildPackages(root, bundleDir, vars) {
	const template = join(root, "crates", "linux", "nfpm.yaml");
	const config = join(bundleDir, "linux", "nfpm.resolved.yaml");
	writeFileSync(config, renderNfpmConfig(readFileSync(template, "utf8"), vars));
	for (const packager of ["deb", "rpm"]) {
		const out = emptyDir(join(bundleDir, packager));
		run(
			"nfpm",
			[
				"package",
				"--config",
				config,
				"--packager",
				packager,
				"--target",
				`${out}/`,
			],
			{ env: { ...process.env, ...vars } },
		);
	}
}

export function bundleLinux({
	root,
	binaryPath,
	bundleDir,
	version,
	arch,
	skipSystemTools,
}) {
	const linuxDir = join(bundleDir, "linux");
	const stageDir = join(linuxDir, "Risuko");
	const appDir = join(linuxDir, "AppDir");
	rmSync(stageDir, { recursive: true, force: true });
	stageTree(root, binaryPath, stageDir);
	makeAppDir(root, stageDir, appDir);
	const result = { bundleDir, stageDir, appDir };
	if (skipSystemTools) {
		return result;
	}

	if (which("appimagetool")) {
		const name = `Risuko_${version}_linux_${arch}.AppImage`;
		result.appImagePath = join(emptyDir(join(bundleDir, "appimage")), name);
		run("appimagetool", ["--no-appstream", appDir, result.appImagePath], {
			env: {
				...process.env,
				ARCH: arch === "arm64" ? "aarch64" : "x86_64",
				APPIMAGE_EXTRACT_AND_RUN: "1",
			},
		});
	}
	if (which("nfpm")) {
		buildPackages(root, bundleDir, {
			VERSION: version,
			NFPM_ARCH: arch === "arm64" ? "arm64" : "amd64",
			STAGE_DIR: stageDir,
			ROOT_DIR: root,
		});
	}
	result.tarball = join(linuxDir, `Risuko_${version}_linux_${arch}.tar.gz`);
	run("tar", ["-czf", result.tarball, "-C", linuxDir, "Risuko"], {
		env: { ...process.env, GZIP: "-9" },
	});
	return result;
}
