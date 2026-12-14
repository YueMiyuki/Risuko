#!/usr/bin/env node
import { spawnSync } from "node:child_process";
import {
	chmodSync,
	copyFileSync,
	existsSync,
	mkdirSync,
	readFileSync,
	realpathSync,
	rmSync,
	statSync,
	symlinkSync,
	writeFileSync,
} from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { signForDistribution } from "./macos-sign.mjs";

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
		progId: "Risuko.Torrent",
		uti: "org.bittorrent.torrent",
		extensions: ["torrent"],
		mimeType: "application/x-bittorrent",
		mimeTypes: ["application/x-bittorrent"],
	},
	{
		name: "Metalink file",
		progId: "Risuko.Metalink",
		uti: "org.metalinker.metalink",
		extensions: ["meta4", "metalink"],
		mimeType: "application/metalink4+xml",
		mimeTypes: ["application/metalink4+xml", "application/metalink+xml"],
	},
	{
		name: "NZB file",
		progId: "Risuko.NZB",
		uti: "org.newzbin.nzb",
		extensions: ["nzb"],
		mimeType: "application/x-nzb",
		mimeTypes: ["application/x-nzb"],
	},
];

function readWorkspaceVersion(root = ROOT) {
	const toml = readFileSync(join(root, "crates", "Cargo.toml"), "utf8");
	const section =
		toml.match(/\[workspace\.package\][\s\S]*?(?=\n\[|$)/)?.[0] ?? toml;
	const match = section.match(/^version\s*=\s*"([^"]+)"/m);
	if (!match) {
		throw new Error("Could not read version from crates/Cargo.toml");
	}
	return match[1];
}

export function resolveCargoTargetDir(root = ROOT) {
	const fromEnv = process.env.CARGO_TARGET_DIR?.trim();
	if (fromEnv) {
		return resolve(fromEnv);
	}
	return join(root, "crates", "target");
}

export function escapeXml(value) {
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
		const mimeLines = assoc.mimeTypes
			.map((mime) => `\t\t\t\t<string>${escapeXml(mime)}</string>`)
			.join("\n");
		return [
			"\t\t<dict>",
			"\t\t\t<key>CFBundleTypeName</key>",
			`\t\t\t<string>${escapeXml(assoc.name)}</string>`,
			"\t\t\t<key>CFBundleTypeRole</key>",
			"\t\t\t<string>Viewer</string>",
			"\t\t\t<key>LSHandlerRank</key>",
			"\t\t\t<string>Alternate</string>",
			"\t\t\t<key>LSItemContentTypes</key>",
			"\t\t\t<array>",
			`\t\t\t\t<string>${escapeXml(assoc.uti)}</string>`,
			"\t\t\t</array>",
			"\t\t\t<key>CFBundleTypeExtensions</key>",
			"\t\t\t<array>",
			extLines,
			"\t\t\t</array>",
			"\t\t\t<key>CFBundleTypeMIMETypes</key>",
			"\t\t\t<array>",
			mimeLines,
			"\t\t\t</array>",
			"\t\t</dict>",
		].join("\n");
	}).join("\n");
	const utiEntries = FILE_ASSOCIATIONS.map((assoc) => {
		const extLines = assoc.extensions
			.map((ext) => `\t\t\t\t\t<string>${escapeXml(ext)}</string>`)
			.join("\n");
		const mimeLines = assoc.mimeTypes
			.map((mime) => `\t\t\t\t\t<string>${escapeXml(mime)}</string>`)
			.join("\n");
		return [
			"\t\t<dict>",
			"\t\t\t<key>UTTypeIdentifier</key>",
			`\t\t\t<string>${escapeXml(assoc.uti)}</string>`,
			"\t\t\t<key>UTTypeDescription</key>",
			`\t\t\t<string>${escapeXml(assoc.name)}</string>`,
			"\t\t\t<key>UTTypeConformsTo</key>",
			"\t\t\t<array>",
			"\t\t\t\t<string>public.data</string>",
			"\t\t\t</array>",
			"\t\t\t<key>UTTypeTagSpecification</key>",
			"\t\t\t<dict>",
			"\t\t\t\t<key>public.filename-extension</key>",
			"\t\t\t\t<array>",
			extLines,
			"\t\t\t\t</array>",
			"\t\t\t\t<key>public.mime-type</key>",
			"\t\t\t\t<array>",
			mimeLines,
			"\t\t\t\t</array>",
			"\t\t\t</dict>",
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
\t<key>LSApplicationCategoryType</key>
\t<string>public.app-category.utilities</string>
\t<key>LSMinimumSystemVersion</key>
\t<string>10.15</string>
\t<key>NSHighResolutionCapable</key>
\t<true/>
\t<key>NSSupportsAutomaticGraphicsSwitching</key>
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
\t<key>UTImportedTypeDeclarations</key>
\t<array>
${utiEntries}
\t</array>
</dict>
</plist>
`;
}

function detectTargetPlatform(target, fallbackPlatform = process.platform) {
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

function detectTargetArch(target, fallbackArch = process.arch) {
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

function runCommand(cmd, args, options = {}) {
	const res = spawnSync(cmd, args, {
		stdio:
			options.input !== undefined ? ["pipe", "inherit", "inherit"] : "inherit",
		env: options.env ?? process.env,
		input: options.input,
	});
	if (res.error) {
		throw res.error;
	}
	if (res.status !== 0) {
		throw new Error(`${cmd} exited with status ${res.status}`);
	}
}

export function encodeMinisignSignature(rawSigText) {
	const trimmed = String(rawSigText ?? "").trim();
	const lines = trimmed.split(/\r?\n/);
	if (
		lines.length < 4 ||
		!lines[0].startsWith("untrusted comment:") ||
		!lines[2].startsWith("trusted comment: ")
	) {
		throw new Error("Invalid minisign signature format");
	}
	return `${Buffer.from(trimmed, "utf8").toString("base64")}\n`;
}

export function signArtifactWithMinisign(
	filePath,
	canonicalName,
	version,
	options = {},
) {
	if (options.skipSystemTools) {
		return "";
	}
	const keyPath = (
		options.minisignKeyPath ??
		process.env.RISUKO_MINISIGN_KEY_PATH ??
		""
	).trim();
	if (!keyPath) {
		return "";
	}
	if (!existsSync(keyPath)) {
		throw new Error(`Minisign secret key not found: ${keyPath}`);
	}
	if (!hasCommand("minisign")) {
		throw new Error("minisign not found on PATH");
	}
	const password =
		options.minisignPassword ?? process.env.MINISIGN_PASSWORD ?? "";
	const rawSigPath = `${filePath}.raw.sig`;
	const sigPath = `${filePath}.sig`;
	rmSync(rawSigPath, { force: true });
	rmSync(sigPath, { force: true });
	try {
		runCommand(
			"minisign",
			[
				"-S",
				"-H",
				"-s",
				keyPath,
				"-m",
				filePath,
				"-t",
				`file:${canonicalName}\tversion:${version}`,
				"-x",
				rawSigPath,
			],
			{ input: `${password}\n` },
		);
		const raw = readFileSync(rawSigPath, "utf8");
		writeFileSync(sigPath, encodeMinisignSignature(raw));
	} finally {
		rmSync(rawSigPath, { force: true });
	}
	return sigPath;
}

export function escapeNsis(value) {
	return String(value)
		.replace(/\$/g, () => "$$")
		.replace(/"/g, () => '$\\"');
}

export function isSameFile(a, b) {
	if (!existsSync(a) || !existsSync(b)) {
		return false;
	}
	try {
		const statA = statSync(a, { bigint: true });
		const statB = statSync(b, { bigint: true });
		if (statA.ino !== 0n && statB.ino !== 0n) {
			return statA.dev === statB.dev && statA.ino === statB.ino;
		}
	} catch {}
	try {
		return realpathSync.native(a) === realpathSync.native(b);
	} catch {
		return resolve(a) === resolve(b);
	}
}

function findMakensis() {
	if (hasCommand("makensis")) {
		return "makensis";
	}
	const defaultPath = "C:\\Program Files (x86)\\NSIS\\makensis.exe";
	if (existsSync(defaultPath)) {
		return defaultPath;
	}
	return "";
}

export function renderNfpmConfig(template, vars) {
	return String(template).replace(/\$\{([A-Z0-9_]+)\}/g, (match, key) =>
		Object.hasOwn(vars, key) ? String(vars[key]) : match,
	);
}

export function renderNsisScript({
	version,
	arch,
	binaryPath,
	licensePath = join(ROOT, "LICENSE"),
	outFile,
	iconPath = "",
}) {
	const uninstall = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall";
	const extraSchemes = URL_SCHEMES.filter((s) => s !== "risuko");
	const extraProtocolsInstall = extraSchemes
		.map(
			(s) =>
				`  WriteRegStr HKCU "Software\\Classes\\${s}" "" "URL:${s} Protocol"\n` +
				`  WriteRegStr HKCU "Software\\Classes\\${s}" "URL Protocol" ""\n` +
				`  WriteRegStr HKCU "Software\\Classes\\${s}\\DefaultIcon" "" "$INSTDIR\\Risuko.exe,0"\n` +
				`  WriteRegStr HKCU "Software\\Classes\\${s}\\shell\\open\\command" "" "$\\"$INSTDIR\\Risuko.exe$\\" $\\"%1$\\""`,
		)
		.join("\n");
	const extraProtocolsUninstall = extraSchemes
		.map(
			(s, idx) =>
				`  ReadRegStr $0 HKCU "Software\\Classes\\${s}\\shell\\open\\command" ""\n` +
				`  StrCmp $0 '$\\"$INSTDIR\\Risuko.exe$\\" $\\"%1$\\"' 0 skip_proto_${idx}\n` +
				`  DeleteRegKey HKCU "Software\\Classes\\${s}"\n` +
				`  skip_proto_${idx}:`,
		)
		.join("\n");
	const fileAssocsInstall = FILE_ASSOCIATIONS.map((assoc) => {
		const progIdKey = `Software\\Classes\\${assoc.progId}`;
		const lines = [
			`  WriteRegStr HKCU "${progIdKey}" "" "${assoc.name}"`,
			`  WriteRegStr HKCU "${progIdKey}\\DefaultIcon" "" "$INSTDIR\\Risuko.exe,0"`,
			`  WriteRegStr HKCU "${progIdKey}\\shell\\open\\command" "" "$\\"$INSTDIR\\Risuko.exe$\\" $\\"%1$\\""`,
		];
		for (const ext of assoc.extensions) {
			lines.push(
				`  WriteRegStr HKCU "Software\\Classes\\.${ext}" "" "${assoc.progId}"`,
				`  WriteRegStr HKCU "Software\\Classes\\.${ext}\\OpenWithProgids" "${assoc.progId}" ""`,
			);
		}
		return lines.join("\n");
	}).join("\n");
	const fileAssocsUninstall = FILE_ASSOCIATIONS.map((assoc, idx) => {
		const progIdKey = `Software\\Classes\\${assoc.progId}`;
		const lines = [];
		for (const ext of assoc.extensions) {
			lines.push(
				`  ReadRegStr $0 HKCU "Software\\Classes\\.${ext}" ""`,
				`  StrCmp $0 "${assoc.progId}" 0 +2`,
				`    DeleteRegValue HKCU "Software\\Classes\\.${ext}" ""`,
				`  DeleteRegValue HKCU "Software\\Classes\\.${ext}\\OpenWithProgids" "${assoc.progId}"`,
			);
		}
		lines.push(
			`  ReadRegStr $0 HKCU "${progIdKey}\\shell\\open\\command" ""`,
			`  StrCmp $0 '$\\"$INSTDIR\\Risuko.exe$\\" $\\"%1$\\"' 0 skip_assoc_${idx}`,
			`  DeleteRegKey HKCU "${progIdKey}"`,
			`  skip_assoc_${idx}:`,
		);
		return lines.join("\n");
	}).join("\n");
	const vars = {
		ARCH: escapeNsis(arch),
		BINARY: escapeNsis(binaryPath),
		EXTRA_PROTOCOLS_INSTALL: extraProtocolsInstall,
		EXTRA_PROTOCOLS_UNINSTALL: extraProtocolsUninstall,
		FILE_ASSOCS_INSTALL: fileAssocsInstall,
		FILE_ASSOCS_UNINSTALL: fileAssocsUninstall,
		ICONS: iconPath
			? `!define MUI_ICON "${escapeNsis(iconPath)}"\n!define MUI_UNICON "${escapeNsis(iconPath)}"`
			: "",
		LEGACY_KEY: `${uninstall}\\Risuko`,
		LICENSE: escapeNsis(licensePath),
		OUTPUT: escapeNsis(outFile),
		PROTOCOL_KEY: "Software\\Classes\\risuko",
		UNINSTALL_KEY: `${uninstall}\\app.risuko.Risuko`,
		VERSION: escapeNsis(version),
	};
	return readFileSync(
		join(ROOT, "crates/windows/installer.nsi"),
		"utf8",
	).replace(/@([A-Z_]+)@/g, (_, key) => vars[key]);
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

		const icnsSrc = join(root, "crates", "icons", "icon.icns");
		if (existsSync(icnsSrc)) {
			copyFileSync(icnsSrc, join(resDir, "icon.icns"));
		}
		copyFileSync(join(root, "LICENSE"), join(resDir, "LICENSE"));

		writeFileSync(
			join(contentsDir, "Info.plist"),
			renderMacInfoPlist({ version }),
		);

		if (
			!skipSystemTools &&
			process.platform === "darwin" &&
			hasCommand("codesign")
		) {
			signForDistribution(appDir);
		}

		const tarball = join(macosDir, "Risuko.app.tar.gz");
		if (!skipSystemTools && hasCommand("tar")) {
			runCommand("tar", ["-czf", tarball, "-C", macosDir, "Risuko.app"], {
				env: { ...process.env, GZIP: "-9" },
			});
			signArtifactWithMinisign(
				tarball,
				`Risuko_${version}_darwin_${arch}.app.tar.gz`,
				version,
				options,
			);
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
			const stagingDir = join(dmgDir, "staging");
			rmSync(stagingDir, { recursive: true, force: true });
			mkdirSync(stagingDir, { recursive: true });
			dmgPath = join(dmgDir, `Risuko_${version}_${arch}.dmg`);
			try {
				runCommand("cp", ["-R", appDir, join(stagingDir, "Risuko.app")]);
				symlinkSync("/Applications", join(stagingDir, "Applications"));
				runCommand("hdiutil", [
					"create",
					"-volname",
					"Risuko",
					"-srcfolder",
					stagingDir,
					"-ov",
					"-format",
					"UDZO",
					dmgPath,
				]);
			} finally {
				rmSync(stagingDir, { recursive: true, force: true });
			}
			signForDistribution(dmgPath);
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
			"crates",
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
			"crates",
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
		const iconSpecs = [
			{
				src: "32x32.png",
				sub: ["32x32", "apps"],
				dest: "app.risuko.Risuko.png",
			},
			{
				src: "64x64.png",
				sub: ["64x64", "apps"],
				dest: "app.risuko.Risuko.png",
			},
			{
				src: "128x128.png",
				sub: ["128x128", "apps"],
				dest: "app.risuko.Risuko.png",
			},
			{
				src: "128x128@2x.png",
				sub: ["256x256", "apps"],
				dest: "app.risuko.Risuko.png",
			},
			{
				src: "icon.svg",
				sub: ["scalable", "apps"],
				dest: "app.risuko.Risuko.svg",
			},
		];
		for (const spec of iconSpecs) {
			const srcFile = join(root, "crates", "icons", spec.src);
			if (existsSync(srcFile)) {
				const destDir = join(
					stageDir,
					"usr",
					"share",
					"icons",
					"hicolor",
					...spec.sub,
				);
				mkdirSync(destDir, { recursive: true });
				copyFileSync(srcFile, join(destDir, spec.dest));
			}
		}
		const iconFile = join(root, "crates", "icons", "128x128.png");

		const appDir = join(linuxDir, "AppDir");
		rmSync(appDir, { recursive: true, force: true });
		mkdirSync(join(appDir, "usr", "bin"), { recursive: true });
		mkdirSync(join(appDir, "usr", "share", "applications"), {
			recursive: true,
		});
		mkdirSync(join(appDir, "usr", "share", "metainfo"), { recursive: true });
		mkdirSync(
			join(appDir, "usr", "share", "icons", "hicolor", "128x128", "apps"),
			{ recursive: true },
		);
		const appRunPath = join(appDir, "AppRun");
		writeFileSync(
			appRunPath,
			'#!/bin/sh\nHERE="$(dirname "$(readlink -f "$0")")"\nexec "$HERE/usr/bin/risuko" "$@"\n',
		);
		chmodSync(appRunPath, 0o755);
		copyFileSync(destBin, join(appDir, "usr", "bin", "risuko"));
		chmodSync(join(appDir, "usr", "bin", "risuko"), 0o755);
		const appDirLicenseDir = join(appDir, "usr", "share", "licenses", "risuko");
		mkdirSync(appDirLicenseDir, { recursive: true });
		copyFileSync(join(root, "LICENSE"), join(appDirLicenseDir, "LICENSE"));
		if (existsSync(desktopFile)) {
			copyFileSync(desktopFile, join(appDir, "app.risuko.Risuko.desktop"));
			copyFileSync(
				desktopFile,
				join(
					appDir,
					"usr",
					"share",
					"applications",
					"app.risuko.Risuko.desktop",
				),
			);
		}
		if (existsSync(metainfoFile)) {
			copyFileSync(
				metainfoFile,
				join(
					appDir,
					"usr",
					"share",
					"metainfo",
					"app.risuko.Risuko.metainfo.xml",
				),
			);
		}
		if (existsSync(iconFile)) {
			copyFileSync(iconFile, join(appDir, "app.risuko.Risuko.png"));
			copyFileSync(
				iconFile,
				join(
					appDir,
					"usr",
					"share",
					"icons",
					"hicolor",
					"128x128",
					"apps",
					"app.risuko.Risuko.png",
				),
			);
		}

		let appImagePath = "";
		if (!skipSystemTools && hasCommand("appimagetool")) {
			const appImageDir = join(bundleDir, "appimage");
			rmSync(appImageDir, { recursive: true, force: true });
			mkdirSync(appImageDir, { recursive: true });
			const canonicalAppImage = `Risuko_${version}_linux_${arch}.AppImage`;
			appImagePath = join(appImageDir, canonicalAppImage);
			runCommand("appimagetool", ["--no-appstream", appDir, appImagePath], {
				env: {
					...process.env,
					ARCH: arch === "arm64" ? "aarch64" : "x86_64",
					APPIMAGE_EXTRACT_AND_RUN: "1",
				},
			});
			signArtifactWithMinisign(
				appImagePath,
				canonicalAppImage,
				version,
				options,
			);
		}

		const nfpmConfig = join(root, "crates", "linux", "nfpm.yaml");
		if (!skipSystemTools && hasCommand("nfpm") && existsSync(nfpmConfig)) {
			const nfpmVars = {
				VERSION: version,
				NFPM_ARCH: arch === "arm64" ? "arm64" : "amd64",
				STAGE_DIR: stageDir,
				ROOT_DIR: root,
			};
			const resolvedNfpmConfig = join(linuxDir, "nfpm.resolved.yaml");
			writeFileSync(
				resolvedNfpmConfig,
				renderNfpmConfig(readFileSync(nfpmConfig, "utf8"), nfpmVars),
			);
			const nfpmEnv = {
				...process.env,
				...nfpmVars,
			};
			for (const packager of ["deb", "rpm"]) {
				const outDir = join(bundleDir, packager);
				rmSync(outDir, { recursive: true, force: true });
				mkdirSync(outDir, { recursive: true });
				runCommand(
					"nfpm",
					[
						"package",
						"--config",
						resolvedNfpmConfig,
						"--packager",
						packager,
						"--target",
						`${outDir}/`,
					],
					{ env: nfpmEnv },
				);
			}
		}

		const tarball = join(linuxDir, `Risuko_${version}_linux_${arch}.tar.gz`);
		if (!skipSystemTools && hasCommand("tar")) {
			runCommand("tar", ["-czf", tarball, "-C", linuxDir, "Risuko"], {
				env: { ...process.env, GZIP: "-9" },
			});
		}

		return {
			platform,
			version,
			bundleDir,
			stageDir,
			appDir,
			appImagePath,
			tarball,
		};
	}

	const portableDest = join(profileDir, "Risuko.exe");
	if (!isSameFile(binaryPath, portableDest)) {
		copyFileSync(binaryPath, portableDest);
	}
	const nsisDir = join(bundleDir, "nsis");
	mkdirSync(nsisDir, { recursive: true });
	const setupFallback = join(nsisDir, `Risuko_${version}_${arch}-setup.exe`);
	const iconIco = join(root, "crates", "icons", "icon.ico");
	const nsisScriptPath = join(nsisDir, "installer.nsi");
	writeFileSync(
		nsisScriptPath,
		renderNsisScript({
			version,
			arch,
			binaryPath: portableDest,
			licensePath: join(root, "LICENSE"),
			outFile: setupFallback,
			iconPath: existsSync(iconIco) ? iconIco : "",
		}),
	);
	if (skipSystemTools) {
		copyFileSync(binaryPath, setupFallback);
	} else {
		const makensis = findMakensis();
		if (!makensis) {
			throw new Error(
				"makensis not found on PATH or at C:\\Program Files (x86)\\NSIS\\makensis.exe",
			);
		}
		runCommand(makensis, [nsisScriptPath]);
	}
	signArtifactWithMinisign(
		setupFallback,
		`Risuko_${version}_win32_${arch}.setup.exe`,
		version,
		options,
	);

	return {
		platform,
		version,
		bundleDir,
		portableDest,
		setupFallback,
		nsisScriptPath,
	};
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
