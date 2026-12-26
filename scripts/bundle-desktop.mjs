#!/usr/bin/env node
import {
	chmodSync,
	copyFileSync,
	existsSync,
	mkdirSync,
	rmSync,
	symlinkSync,
	writeFileSync,
} from "node:fs";
import { join } from "node:path";
import { FILE_ASSOCIATIONS, URL_SCHEMES } from "./bundle/associations.mjs";
import { bundleLinux } from "./bundle/linux.mjs";
import { bundleWindows } from "./bundle/windows.mjs";
import {
	cargoTargetDir,
	escapeXml,
	ROOT,
	workspaceVersion,
} from "./lib/repo.mjs";
import { isMain, run } from "./lib/run.mjs";
import { signForDistribution } from "./macos-sign.mjs";

function strings(values, depth) {
	const indent = "\t".repeat(depth);
	return values
		.map((value) => `${indent}<string>${escapeXml(value)}</string>`)
		.join("\n");
}

function documentType({ name, uti, extensions, mimeTypes }) {
	return `\t\t<dict>
\t\t\t<key>CFBundleTypeName</key>
\t\t\t<string>${escapeXml(name)}</string>
\t\t\t<key>CFBundleTypeRole</key>
\t\t\t<string>Viewer</string>
\t\t\t<key>LSHandlerRank</key>
\t\t\t<string>Alternate</string>
\t\t\t<key>LSItemContentTypes</key>
\t\t\t<array>
${strings([uti], 4)}
\t\t\t</array>
\t\t\t<key>CFBundleTypeExtensions</key>
\t\t\t<array>
${strings(extensions, 4)}
\t\t\t</array>
\t\t\t<key>CFBundleTypeMIMETypes</key>
\t\t\t<array>
${strings(mimeTypes, 4)}
\t\t\t</array>
\t\t</dict>`;
}

function importedType({ name, uti, extensions, mimeTypes }) {
	return `\t\t<dict>
\t\t\t<key>UTTypeIdentifier</key>
\t\t\t<string>${escapeXml(uti)}</string>
\t\t\t<key>UTTypeDescription</key>
\t\t\t<string>${escapeXml(name)}</string>
\t\t\t<key>UTTypeConformsTo</key>
\t\t\t<array>
\t\t\t\t<string>public.data</string>
\t\t\t</array>
\t\t\t<key>UTTypeTagSpecification</key>
\t\t\t<dict>
\t\t\t\t<key>public.filename-extension</key>
\t\t\t\t<array>
${strings(extensions, 5)}
\t\t\t\t</array>
\t\t\t\t<key>public.mime-type</key>
\t\t\t\t<array>
${strings(mimeTypes, 5)}
\t\t\t\t</array>
\t\t\t</dict>
\t\t</dict>`;
}

export function renderMacInfoPlist({ version }) {
	const docEntries = FILE_ASSOCIATIONS.map(documentType).join("\n");
	const utiEntries = FILE_ASSOCIATIONS.map(importedType).join("\n");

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
${strings(URL_SCHEMES, 4)}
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

function platformOf(target) {
	if (!target) {
		return process.platform;
	}
	if (target.includes("apple-darwin")) {
		return "darwin";
	}
	return target.includes("windows") ? "win32" : "linux";
}

function archOf(target) {
	if (!target) {
		return process.arch;
	}
	if (target.startsWith("aarch64")) {
		return "arm64";
	}
	return target.startsWith("i686") ? "ia32" : "x64";
}

function makeDmg(appDir, dmgPath) {
	const staging = join(dmgPath, "..", "staging");
	rmSync(staging, { recursive: true, force: true });
	mkdirSync(staging, { recursive: true });
	try {
		run("cp", ["-R", appDir, join(staging, "Risuko.app")]);
		symlinkSync("/Applications", join(staging, "Applications"));
		run("hdiutil", [
			"create",
			"-volname",
			"Risuko",
			"-srcfolder",
			staging,
			"-ov",
			"-format",
			"UDZO",
			dmgPath,
		]);
	} finally {
		rmSync(staging, { recursive: true, force: true });
	}
}

function bundleMac({
	root,
	binaryPath,
	bundleDir,
	version,
	arch,
	dmg,
	skipSystemTools,
}) {
	const macosDir = join(bundleDir, "macos");
	const appDir = join(macosDir, "Risuko.app");
	const contents = join(appDir, "Contents");
	const resources = join(contents, "Resources");
	rmSync(appDir, { recursive: true, force: true });
	mkdirSync(join(contents, "MacOS"), { recursive: true });
	mkdirSync(resources, { recursive: true });

	const binary = join(contents, "MacOS", "Risuko");
	copyFileSync(binaryPath, binary);
	chmodSync(binary, 0o755);
	const icon = join(root, "crates", "icons", "icon.icns");
	if (existsSync(icon)) {
		copyFileSync(icon, join(resources, "icon.icns"));
	}
	copyFileSync(join(root, "LICENSE"), join(resources, "LICENSE"));
	writeFileSync(join(contents, "Info.plist"), renderMacInfoPlist({ version }));

	const result = { bundleDir, appDir };
	if (skipSystemTools) {
		return result;
	}
	const isMac = process.platform === "darwin";
	if (isMac) {
		signForDistribution(appDir);
	}
	result.tarball = join(macosDir, "Risuko.app.tar.gz");
	run("tar", ["-czf", result.tarball, "-C", macosDir, "Risuko.app"], {
		env: { ...process.env, GZIP: "-9" },
	});
	if (dmg && isMac) {
		mkdirSync(join(bundleDir, "dmg"), { recursive: true });
		result.dmgPath = join(bundleDir, "dmg", `Risuko_${version}_${arch}.dmg`);
		makeDmg(appDir, result.dmgPath);
		signForDistribution(result.dmgPath);
	}
	return result;
}

export function bundleDesktop({
	root = ROOT,
	target = "",
	profile = "release",
	targetDir = cargoTargetDir(root),
	dmg = false,
	skipSystemTools = false,
} = {}) {
	const platform = platformOf(target);
	const profileDir = join(targetDir, target, profile);
	const bundleDir = join(profileDir, "bundle");
	const binaryPath = join(
		profileDir,
		platform === "win32" ? "risuko.exe" : "risuko",
	);
	if (!existsSync(binaryPath)) {
		throw new Error(`Built desktop binary not found: ${binaryPath}`);
	}
	mkdirSync(bundleDir, { recursive: true });
	const bundle =
		{ darwin: bundleMac, win32: bundleWindows }[platform] ?? bundleLinux;
	const version = workspaceVersion(root);
	const result = bundle({
		root,
		binaryPath,
		profileDir,
		bundleDir,
		version,
		arch: archOf(target),
		dmg,
		skipSystemTools,
	});
	return { platform, version, ...result };
}

function parseArgs(argv) {
	const options = {};
	for (let i = 0; i < argv.length; i += 1) {
		// pnpm passes its separator through
		if (argv[i] === "--") {
			continue;
		}
		if (argv[i] === "--dmg") {
			options.dmg = true;
		} else if (["--target", "--profile"].includes(argv[i]) && argv[i + 1]) {
			options[argv[i].slice(2)] = argv[++i];
		} else {
			throw new Error(`Unknown argument: ${argv[i]}`);
		}
	}
	return options;
}

if (isMain(import.meta)) {
	const result = bundleDesktop(parseArgs(process.argv.slice(2)));
	console.log(JSON.stringify(result, null, 2));
}
