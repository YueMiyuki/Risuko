import assert from "node:assert/strict";
import {
	existsSync,
	linkSync,
	mkdirSync,
	mkdtempSync,
	readFileSync,
	rmSync,
	writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import test from "node:test";

import {
	bundleDesktop,
	encodeMinisignSignature,
	escapeNsis,
	FILE_ASSOCIATIONS,
	isSameFile,
	renderMacInfoPlist,
	renderNfpmConfig,
	renderNsisScript,
	signArtifactWithMinisign,
	URL_SCHEMES,
} from "./bundle-desktop.mjs";

function write(path, contents) {
	mkdirSync(dirname(path), { recursive: true });
	writeFileSync(path, contents);
}

function withFixture(callback) {
	const root = mkdtempSync(join(tmpdir(), "risuko-bundle-desktop-"));
	try {
		write(
			join(root, "crates", "Cargo.toml"),
			'[workspace]\nmembers = []\n\n[workspace.package]\nversion = "1.3.0"\n',
		);
		write(join(root, "LICENSE"), "MIT\n");
		write(join(root, "crates", "icons", "icon.icns"), "icns");
		write(join(root, "crates", "icons", "128x128.png"), "png");
		write(
			join(root, "crates", "linux", "app.risuko.Risuko.desktop"),
			"[Desktop Entry]\n",
		);
		write(
			join(root, "crates", "linux", "app.risuko.Risuko.metainfo.xml"),
			"<component/>\n",
		);
		return callback(root);
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
}

test("renderMacInfoPlist includes identifier, executable, all 11 schemes, and all document types", () => {
	const plist = renderMacInfoPlist({ version: "1.3.0" });
	assert.match(
		plist,
		/<key>CFBundleIdentifier<\/key>\s*<string>app\.risuko\.Risuko<\/string>/,
	);
	assert.match(
		plist,
		/<key>CFBundleExecutable<\/key>\s*<string>Risuko<\/string>/,
	);
	assert.match(
		plist,
		/<key>LSMinimumSystemVersion<\/key>\s*<string>10\.15<\/string>/,
	);
	assert.match(plist, /<key>NSAppleEventsUsageDescription<\/key>/);
	for (const scheme of URL_SCHEMES) {
		assert.match(
			plist,
			new RegExp(`<string>${scheme}</string>`),
			`missing scheme ${scheme}`,
		);
	}
	assert.equal(URL_SCHEMES.length, 11);
	for (const assoc of FILE_ASSOCIATIONS) {
		for (const ext of assoc.extensions) {
			assert.match(
				plist,
				new RegExp(`<string>${ext}</string>`),
				`missing ext ${ext}`,
			);
		}
	}
});

test("bundleDesktop creates macOS Risuko.app with Info.plist, icon, LICENSE, and Risuko executable", () => {
	withFixture((root) => {
		const targetDir = join(root, "crates", "target");
		const bin = join(targetDir, "aarch64-apple-darwin", "release", "risuko");
		write(bin, "#!/bin/sh\necho ok\n");

		const res = bundleDesktop({
			root,
			cargoTargetDir: targetDir,
			target: "aarch64-apple-darwin",
			skipSystemTools: true,
		});

		assert.equal(res.platform, "darwin");
		assert.equal(
			existsSync(join(res.appDir, "Contents", "MacOS", "Risuko")),
			true,
		);
		assert.equal(
			existsSync(join(res.appDir, "Contents", "Resources", "icon.icns")),
			true,
		);
		assert.equal(
			existsSync(join(res.appDir, "Contents", "Resources", "LICENSE")),
			true,
		);
		const plist = readFileSync(
			join(res.appDir, "Contents", "Info.plist"),
			"utf8",
		);
		assert.match(plist, /<string>1\.3\.0<\/string>/);
	});
});

test("bundleDesktop creates Linux staging tree with binary, desktop file, metainfo, icon, and LICENSE", () => {
	withFixture((root) => {
		const targetDir = join(root, "crates", "target");
		const bin = join(
			targetDir,
			"x86_64-unknown-linux-gnu",
			"release",
			"risuko",
		);
		write(bin, "elf");

		const res = bundleDesktop({
			root,
			cargoTargetDir: targetDir,
			target: "x86_64-unknown-linux-gnu",
			skipSystemTools: true,
		});

		assert.equal(res.platform, "linux");
		assert.equal(existsSync(join(res.stageDir, "usr", "bin", "risuko")), true);
		assert.equal(
			existsSync(
				join(
					res.stageDir,
					"usr",
					"share",
					"applications",
					"app.risuko.Risuko.desktop",
				),
			),
			true,
		);
		assert.equal(
			existsSync(
				join(
					res.stageDir,
					"usr",
					"share",
					"metainfo",
					"app.risuko.Risuko.metainfo.xml",
				),
			),
			true,
		);
		assert.equal(
			existsSync(
				join(
					res.stageDir,
					"usr",
					"share",
					"icons",
					"hicolor",
					"128x128",
					"apps",
					"app.risuko.Risuko.png",
				),
			),
			true,
		);
		assert.equal(existsSync(join(res.appDir, "AppRun")), true);
		assert.equal(existsSync(join(res.appDir, "app.risuko.Risuko.png")), true);
		assert.equal(
			existsSync(
				join(res.appDir, "usr", "share", "licenses", "risuko", "LICENSE"),
			),
			true,
		);
	});
});

test("bundleDesktop copies Windows executable to Risuko.exe and writes NSIS installer script", () => {
	withFixture((root) => {
		const targetDir = join(root, "crates", "target");
		const bin = join(
			targetDir,
			"x86_64-pc-windows-msvc",
			"release",
			"risuko.exe",
		);
		write(bin, "mz");

		const res = bundleDesktop({
			root,
			cargoTargetDir: targetDir,
			target: "x86_64-pc-windows-msvc",
			skipSystemTools: true,
		});

		assert.equal(res.platform, "win32");
		assert.equal(existsSync(res.portableDest), true);
		assert.equal(existsSync(res.setupFallback), true);
		assert.equal(existsSync(res.nsisScriptPath), true);
		const nsi = readFileSync(res.nsisScriptPath, "utf8");
		assert.match(nsi, /SetCompressor \/SOLID lzma/);
		assert.match(nsi, /Uninstall\.exe/);
		assert.ok(
			nsi.includes(`File "/oname=LICENSE.txt" "${join(root, "LICENSE")}"`),
		);
	});
});

test("encodeMinisignSignature wraps raw 4-line minisign into single-line base64", () => {
	const raw = [
		"untrusted comment: signature from minisign secret key",
		"RWT6M0g3AAAAAAAAAAAAAAAAAAAAAA==",
		"trusted comment: file:Risuko_1.4.0_darwin_arm64.app.tar.gz\tversion:1.4.0",
		"BBBBBBBBBBBBBBBBBBBBBBBBBBBBBB==",
	].join("\n");
	const encoded = encodeMinisignSignature(raw);
	assert.equal(encoded.trim().includes("\n"), false);
	assert.equal(Buffer.from(encoded.trim(), "base64").toString("utf8"), raw);
	assert.throws(() => encodeMinisignSignature("not a signature"));
});

test("escapeNsis doubles dollar signs and escapes double quotes", () => {
	assert.equal(escapeNsis("C:\\$build\\Risuko.exe"), "C:\\$$build\\Risuko.exe");
	assert.equal(escapeNsis('a$b"c$$d'), 'a$$b$\\"c$$$$d');
});

test("renderNsisScript escapes special characters, writes Windows uninstall key, QuietUninstallString, and risuko protocol handler", () => {
	const nsi = renderNsisScript({
		version: "1.4.0",
		arch: "x64",
		binaryPath: "C:\\$build\\Risuko.exe",
		licensePath: "C:\\$build\\LICENSE",
		outFile: "C:\\out\\Risuko_1.4.0_x64-setup.exe",
	});
	assert.match(nsi, /Unicode True/);
	assert.match(nsi, /RequestExecutionLevel user/);
	assert.match(nsi, /DisplayVersion" "1\.4\.0"/);
	assert.match(nsi, /File "\/oname=Risuko\.exe" "C:\\\$\$build\\Risuko\.exe"/);
	assert.match(nsi, /File "\/oname=LICENSE\.txt" "C:\\\$\$build\\LICENSE"/);
	assert.match(nsi, /Delete "\$INSTDIR\\LICENSE\.txt"/);
	assert.doesNotMatch(nsi, /@[A-Z_]+@|undefined/);
	assert.match(
		nsi,
		/Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\app\.risuko\.Risuko/,
	);
	assert.doesNotMatch(nsi, /Software\\Microsoft\\CurrentVersion\\Uninstall/);
	assert.match(
		nsi,
		/"QuietUninstallString" "\$\\"(\$INSTDIR)\\Uninstall\.exe\$\\" \/S"/,
	);
	assert.match(
		nsi,
		/WriteRegStr HKCU "Software\\Classes\\risuko" "" "URL:risuko Protocol"/,
	);
	assert.match(
		nsi,
		/WriteRegStr HKCU "Software\\Classes\\risuko" "URL Protocol" ""/,
	);
	assert.match(
		nsi,
		/WriteRegStr HKCU "Software\\Classes\\risuko\\shell\\open\\command" "" "\$\\"(\$INSTDIR)\\Risuko\.exe\$\\" \$\\"%1\$\\""/,
	);
	assert.match(nsi, /DeleteRegKey HKCU "Software\\Classes\\risuko"/);

	const stageIdx = nsi.indexOf('File "/oname=Risuko.exe"');
	const prevLocWriteIdx = nsi.indexOf(
		'WriteRegStr HKCU "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\app.risuko.Risuko" "PreviousInstallLocation"',
	);
	const regIdx = nsi.indexOf(
		'WriteRegStr HKCU "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\app.risuko.Risuko" "InstallLocation"',
	);
	const clearAfterRegIdx = nsi.indexOf('StrCpy $StagedNewDir ""', regIdx);
	const deleteLegacyRegIdx = nsi.indexOf(
		'DeleteRegKey HKCU64 "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Risuko"',
	);
	const displayNameIdx = nsi.indexOf(
		'WriteRegStr HKCU "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\app.risuko.Risuko" "DisplayName"',
	);
	const protocolCmdIdx = nsi.indexOf(
		'WriteRegStr HKCU "Software\\Classes\\risuko\\shell\\open\\command"',
	);
	const retireCurrentIdx = nsi.indexOf('Delete "$CurrentDir\\Risuko.exe"');
	const retirePrevIdx = nsi.indexOf('Delete "$PrevDir\\Risuko.exe"');
	const deletePrevLocIdx = nsi.indexOf(
		'DeleteRegValue HKCU "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\app.risuko.Risuko" "PreviousInstallLocation"',
	);
	const relocateLegacyMatch = nsi.match(
		/\$\{AndIf\} \$INSTDIR != \$LegacyDir\r?\n\s+Call UninstallLegacy/,
	);
	const onInitFn = nsi.slice(
		nsi.indexOf("Function .onInit"),
		nsi.indexOf("FunctionEnd"),
	);
	const uninstallLegacyFn = nsi.slice(
		nsi.indexOf("Function UninstallLegacy"),
		nsi.indexOf("Function CheckWritable"),
	);
	assert.ok(
		onInitFn.indexOf('StrCpy $INSTDIR "$CurrentDir"') > 0 &&
			onInitFn.indexOf('StrCpy $INSTDIR "$CurrentDir"') <
				onInitFn.indexOf('StrCpy $INSTDIR "$LegacyDir"'),
		".onInit must prefer registered CurrentDir over LegacyDir",
	);
	assert.ok(
		stageIdx > 0 && prevLocWriteIdx > stageIdx && regIdx > prevLocWriteIdx,
		"PreviousInstallLocation and InstallLocation must commit after staging files",
	);
	assert.ok(
		clearAfterRegIdx > regIdx &&
			deleteLegacyRegIdx > clearAfterRegIdx &&
			deleteLegacyRegIdx < displayNameIdx &&
			displayNameIdx < protocolCmdIdx,
		"staged rollback marker and stale legacy registration must clear right after InstallLocation before metadata and protocol writes",
	);
	assert.ok(
		retireCurrentIdx > protocolCmdIdx &&
			retirePrevIdx > retireCurrentIdx &&
			deletePrevLocIdx > retirePrevIdx,
		"old 2.x installs and PreviousInstallLocation marker must be retired only after all registration commits",
	);
	assert.ok(
		relocateLegacyMatch && relocateLegacyMatch.index > stageIdx,
		"legacy relocation must stage new files before running legacy uninstaller",
	);
	assert.match(
		uninstallLegacyFn,
		/IfFileExists "\$LegacyDir\\Risuko\.exe" fail\r?\n\s+StrCpy \$StagedNewDir ""\r?\n\s+Delete "\$LegacyDir\\Uninstall\.exe"\r?\n\s+RMDir "\$LegacyDir"/,
		"post-retirement legacy Uninstall.exe cleanup must preserve staged replacement and stay best-effort",
	);
	assert.match(
		onInitFn,
		/IfFileExists "\$PrevDir\\Risuko\.exe" \+2 0\r?\n\s+StrCpy \$PrevDir ""/,
		".onInit must ignore PreviousInstallLocation when Risuko.exe is no longer present there",
	);
	assert.match(
		nsi,
		/IfFileExists "\$CurrentDir\\Risuko\.exe" 0 skip_retire_current/,
		"retiring CurrentDir must verify Risuko.exe exists before deleting Uninstall.exe",
	);
	assert.match(
		nsi,
		/IfFileExists "\$PrevDir\\Risuko\.exe" 0 skip_retire_prev/,
		"retiring PrevDir must verify Risuko.exe exists before deleting Uninstall.exe",
	);
	assert.match(nsi, /Delete "\$StagedNewDir\\Risuko\.exe"/);
	assert.match(nsi, /Delete "\$StagedNewDir\\Uninstall\.exe"/);
});

test("isSameFile checks file identity instead of lowercasing paths", () => {
	withFixture((root) => {
		const a = join(root, "alpha.exe");
		const b = join(root, "beta.exe");
		const link = join(root, "alpha-link.exe");
		write(a, "one");
		write(b, "two");
		linkSync(a, link);

		assert.equal(isSameFile(a, a), true);
		assert.equal(isSameFile(a, link), true);
		assert.equal(isSameFile(a, b), false);
		assert.equal(isSameFile(a, join(root, "missing.exe")), false);

		const lower = join(root, "casecheck.exe");
		const upper = join(root, "CaseCheck.exe");
		write(lower, "lower");
		if (!existsSync(upper)) {
			assert.equal(isSameFile(lower, upper), false);
			write(upper, "upper");
			assert.equal(isSameFile(lower, upper), false);
		} else {
			assert.equal(isSameFile(lower, upper), true);
		}
	});
});

test("bundleDesktop updates distinct Windows portable output even when Risuko.exe already exists", () => {
	withFixture((root) => {
		const targetDir = join(root, "crates", "target");
		const profileDir = join(targetDir, "x86_64-pc-windows-msvc", "release");
		const bin = join(profileDir, "custom-risuko.exe");
		const existingPortable = join(profileDir, "Risuko.exe");
		write(bin, "fresh-binary");
		write(existingPortable, "stale-binary");

		const res = bundleDesktop({
			root,
			cargoTargetDir: targetDir,
			target: "x86_64-pc-windows-msvc",
			binaryPath: bin,
			skipSystemTools: true,
		});

		assert.equal(readFileSync(res.portableDest, "utf8"), "fresh-binary");
	});
});

test("signArtifactWithMinisign throws when keyPath is set but missing", () => {
	withFixture((root) => {
		const artifact = join(root, "artifact.bin");
		write(artifact, "data");
		assert.equal(
			signArtifactWithMinisign(artifact, "artifact.bin", "1.4.0", {
				minisignKeyPath: "",
			}),
			"",
		);
		assert.throws(
			() =>
				signArtifactWithMinisign(artifact, "artifact.bin", "1.4.0", {
					minisignKeyPath: join(root, "nonexistent.key"),
				}),
			/Minisign secret key not found/,
		);
	});
});

test("renderNfpmConfig resolves STAGE_DIR, ROOT_DIR, VERSION, and NFPM_ARCH placeholders", () => {
	const resolved = renderNfpmConfig(
		`arch: \${NFPM_ARCH}\nversion: \${VERSION}\nsrc: \${STAGE_DIR}/usr/bin/risuko\nlic: \${ROOT_DIR}/LICENSE\nkeep: \${OTHER}\n`,
		{
			NFPM_ARCH: "amd64",
			VERSION: "2.0.0",
			STAGE_DIR: "/tmp/stage/Risuko",
			ROOT_DIR: "/repo/Risuko",
		},
	);
	assert.equal(
		resolved,
		`arch: amd64\nversion: 2.0.0\nsrc: /tmp/stage/Risuko/usr/bin/risuko\nlic: /repo/Risuko/LICENSE\nkeep: \${OTHER}\n`,
	);
});
