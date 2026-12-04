#!/usr/bin/env node
import { spawnSync } from "node:child_process";
import {
	chmodSync,
	copyFileSync,
	existsSync,
	mkdirSync,
	readFileSync,
	rmSync,
	writeFileSync,
} from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const SCRIPT_DIR = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(SCRIPT_DIR, "..");

export const URL_SCHEMES = [
	"risuko",
	"magnet",
	"thunder",
	"ed2k",
	"adc",
	"adcs",
	"dchub",
	"nmdc",
	"gnutella",
	"gnet",
	"g2",
];

export const FILE_ASSOCIATIONS = [
	{
		name: "BitTorrent file",
		extensions: ["torrent"],
		mimeType: "application/x-bittorrent",
	},
	{
		name: "Metalink file",
		extensions: ["meta4", "metalink"],
		mimeType: "application/metalink4+xml",
	},
	{
		name: "NZB file",
		extensions: ["nzb"],
		mimeType: "application/x-nzb",
	},
];

export function readWorkspaceVersion(root = ROOT) {
	const toml = readFileSync(join(root, "src-tauri", "Cargo.toml"), "utf8");
	const section =
		toml.match(/\[workspace\.package\][\s\S]*?(?=\n\[|$)/)?.[0] ?? toml;
	const match = section.match(/^version\s*=\s*"([^"]+)"/m);
	if (!match) {
		throw new Error("Could not read version from src-tauri/Cargo.toml");
	}
	return match[1];
}

export function resolveCargoTargetDir(root = ROOT) {
	const fromEnv = process.env.CARGO_TARGET_DIR?.trim();
	if (fromEnv) {
		return resolve(fromEnv);
	}
	return join(root, "src-tauri", "target");
}

function escapeXml(value) {
	return String(value)
		.replace(/&/g, "&amp;")
		.replace(/</g, "&lt;")
		.replace(/>/g, "&gt;");
}

export function renderMacInfoPlist({ version }) {
	const schemeLines = URL_SCHEMES.map(
		(s) => `\t\t\t\t<string>${escapeXml(s)}</string>`,
	).join("\n");
	const docEntries = FILE_ASSOCIATIONS.map((assoc) => {
		const extLines = assoc.extensions
			.map((ext) => `\t\t\t\t<string>${escapeXml(ext)}</string>`)
			.join("\n");
		return [
			"\t\t<dict>",
			"\t\t\t<key>CFBundleTypeName</key>",
			`\t\t\t<string>${escapeXml(assoc.name)}</string>`,
			"\t\t\t<key>CFBundleTypeRole</key>",
			"\t\t\t<string>Viewer</string>",
			"\t\t\t<key>CFBundleTypeExtensions</key>",
			"\t\t\t<array>",
			extLines,
			"\t\t\t</array>",
			"\t\t\t<key>CFBundleTypeMIMETypes</key>",
			"\t\t\t<array>",
			`\t\t\t\t<string>${escapeXml(assoc.mimeType)}</string>`,
			"\t\t\t</array>",
			"\t\t</dict>",
		].join("\n");
	}).join("\n");

	return `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
\t<key>CFBundleName</key>
\t<string>Risuko</string>
\t<key>CFBundleDisplayName</key>
\t<string>Risuko</string>
\t<key>CFBundleIdentifier</key>
\t<string>app.risuko.Risuko</string>
\t<key>CFBundleVersion</key>
\t<string>${escapeXml(version)}</string>
\t<key>CFBundleShortVersionString</key>
\t<string>${escapeXml(version)}</string>
\t<key>CFBundleExecutable</key>
\t<string>Risuko</string>
\t<key>CFBundlePackageType</key>
\t<string>APPL</string>
\t<key>CFBundleIconFile</key>
\t<string>icon.icns</string>
\t<key>LSMinimumSystemVersion</key>
\t<string>10.15</string>
\t<key>NSHighResolutionCapable</key>
\t<true/>
\t<key>NSAppleEventsUsageDescription</key>
\t<string>Risuko asks the system to shut down when downloads finish, if you turn that option on.</string>
\t<key>CFBundleURLTypes</key>
\t<array>
\t\t<dict>
\t\t\t<key>CFBundleURLName</key>
\t\t\t<string>app.risuko.Risuko</string>
\t\t\t<key>CFBundleURLSchemes</key>
\t\t\t<array>
${schemeLines}
\t\t\t</array>
\t\t</dict>
\t</array>
\t<key>CFBundleDocumentTypes</key>
\t<array>
${docEntries}
\t</array>
</dict>
</plist>
`;
}

export function detectTargetPlatform(
	target,
	fallbackPlatform = process.platform,
) {
	if (!target) {
		return fallbackPlatform;
	}
	if (target.includes("apple-darwin")) {
		return "darwin";
	}
	if (target.includes("windows")) {
		return "win32";
	}
	if (target.includes("linux")) {
		return "linux";
	}
	return fallbackPlatform;
}

export function detectTargetArch(target, fallbackArch = process.arch) {
	if (!target) {
		return fallbackArch;
	}
	if (target.startsWith("aarch64")) {
		return "arm64";
	}
	if (target.startsWith("i686")) {
		return "ia32";
	}
	return "x64";
}

function hasCommand(cmd) {
	const check = spawnSync(
		process.platform === "win32" ? "where" : "which",
		[cmd],
		{
			stdio: "ignore",
		},
	);
	return check.status === 0;
}

function runCommand(cmd, args) {
	const res = spawnSync(cmd, args, { stdio: "inherit" });
	if (res.error) {
		throw res.error;
	}
	if (res.status !== 0) {
		throw new Error(`${cmd} exited with status ${res.status}`);
	}
}

export function bundleDesktop(options = {}) {
	const root = resolve(options.root ?? ROOT);
	const target = options.target || "";
	const profile = options.profile || "release";
	const version = options.version || readWorkspaceVersion(root);
	const platform = options.platform || detectTargetPlatform(target);
	const arch = options.arch || detectTargetArch(target);
	const createDmg = Boolean(options.dmg);
	const skipSystemTools = Boolean(options.skipSystemTools);

	const cargoTargetDir = resolve(
		options.cargoTargetDir ?? resolveCargoTargetDir(root),
	);
	const profileDir = target
		? join(cargoTargetDir, target, profile)
		: join(cargoTargetDir, profile);
	const bundleDir = join(profileDir, "bundle");
	mkdirSync(bundleDir, { recursive: true });

	const exeName = platform === "win32" ? "risuko.exe" : "risuko";
	const binaryPath = options.binaryPath
		? resolve(options.binaryPath)
		: join(profileDir, exeName);
	if (!existsSync(binaryPath)) {
		throw new Error(`Built desktop binary not found: ${binaryPath}`);
	}

	if (platform === "darwin") {
		const macosDir = join(bundleDir, "macos");
		const appDir = join(macosDir, "Risuko.app");
		const contentsDir = join(appDir, "Contents");
		const binDir = join(contentsDir, "MacOS");
		const resDir = join(contentsDir, "Resources");

		rmSync(appDir, { recursive: true, force: true });
		mkdirSync(binDir, { recursive: true });
		mkdirSync(resDir, { recursive: true });

		const destBin = join(binDir, "Risuko");
		copyFileSync(binaryPath, destBin);
		chmodSync(destBin, 0o755);

		const icnsSrc = join(root, "src-tauri", "icons", "icon.icns");
		if (existsSync(icnsSrc)) {
			copyFileSync(icnsSrc, join(resDir, "icon.icns"));
		}

		writeFileSync(
			join(contentsDir, "Info.plist"),
			renderMacInfoPlist({ version }),
		);

		if (
			!skipSystemTools &&
			process.platform === "darwin" &&
			hasCommand("codesign")
		) {
			runCommand("codesign", ["--force", "--deep", "--sign", "-", appDir]);
		}

		const tarball = join(macosDir, "Risuko.app.tar.gz");
		if (!skipSystemTools && hasCommand("tar")) {
			runCommand("tar", ["-czf", tarball, "-C", macosDir, "Risuko.app"]);
		}

		let dmgPath = "";
		if (
			createDmg &&
			!skipSystemTools &&
			process.platform === "darwin" &&
			hasCommand("hdiutil")
		) {
			const dmgDir = join(bundleDir, "dmg");
			mkdirSync(dmgDir, { recursive: true });
			dmgPath = join(dmgDir, `Risuko_${version}_${arch}.dmg`);
			runCommand("hdiutil", [
				"create",
				"-volname",
				"Risuko",
				"-srcfolder",
				appDir,
				"-ov",
				"-format",
				"UDZO",
				dmgPath,
			]);
		}

		return { platform, version, bundleDir, appDir, tarball, dmgPath };
	}

	if (platform === "linux") {
		const linuxDir = join(bundleDir, "linux");
		const stageDir = join(linuxDir, "Risuko");
		rmSync(stageDir, { recursive: true, force: true });
		mkdirSync(join(stageDir, "usr", "bin"), { recursive: true });
		mkdirSync(join(stageDir, "usr", "share", "applications"), {
			recursive: true,
		});
		mkdirSync(join(stageDir, "usr", "share", "metainfo"), { recursive: true });
		mkdirSync(
			join(stageDir, "usr", "share", "icons", "hicolor", "128x128", "apps"),
			{
				recursive: true,
			},
		);

		const destBin = join(stageDir, "usr", "bin", "risuko");
		copyFileSync(binaryPath, destBin);
		chmodSync(destBin, 0o755);

		const desktopFile = join(
			root,
			"src-tauri",
			"linux",
			"app.risuko.Risuko.desktop",
		);
		if (existsSync(desktopFile)) {
			copyFileSync(
				desktopFile,
				join(
					stageDir,
					"usr",
					"share",
					"applications",
					"app.risuko.Risuko.desktop",
				),
			);
		}
		const metainfoFile = join(
			root,
			"src-tauri",
			"linux",
			"app.risuko.Risuko.metainfo.xml",
		);
		if (existsSync(metainfoFile)) {
			copyFileSync(
				metainfoFile,
				join(
					stageDir,
					"usr",
					"share",
					"metainfo",
					"app.risuko.Risuko.metainfo.xml",
				),
			);
		}
		const iconFile = join(root, "src-tauri", "icons", "128x128.png");
		if (existsSync(iconFile)) {
			copyFileSync(
				iconFile,
				join(
					stageDir,
					"usr",
					"share",
					"icons",
					"hicolor",
					"128x128",
					"apps",
					"risuko.png",
				),
			);
		}

		const tarball = join(linuxDir, `Risuko_${version}_linux_${arch}.tar.gz`);
		if (!skipSystemTools && hasCommand("tar")) {
			runCommand("tar", ["-czf", tarball, "-C", linuxDir, "Risuko"]);
		}

		return { platform, version, bundleDir, stageDir, tarball };
	}

	const portableDest = join(profileDir, "Risuko.exe");
	if (resolve(binaryPath) !== resolve(portableDest)) {
		copyFileSync(binaryPath, portableDest);
	}
	const nsisDir = join(bundleDir, "nsis");
	mkdirSync(nsisDir, { recursive: true });
	const setupFallback = join(nsisDir, `Risuko_${version}_${arch}-setup.exe`);
	copyFileSync(binaryPath, setupFallback);

	return { platform, version, bundleDir, portableDest, setupFallback };
}

function parseArgs(argv) {
	const opts = { target: "", profile: "release", dmg: false };
	for (let i = 0; i < argv.length; i += 1) {
		const arg = argv[i];
		if (arg === "--target" && argv[i + 1]) {
			opts.target = argv[i + 1];
			i += 1;
		} else if (arg === "--profile" && argv[i + 1]) {
			opts.profile = argv[i + 1];
			i += 1;
		} else if (arg === "--dmg") {
			opts.dmg = true;
		}
	}
	return opts;
}

if (
	process.argv[1] &&
	import.meta.url === pathToFileURL(process.argv[1]).href
) {
	const result = bundleDesktop(parseArgs(process.argv.slice(2)));
	console.log(JSON.stringify(result, null, 2));
}
