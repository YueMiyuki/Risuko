import {
	copyFileSync,
	existsSync,
	mkdirSync,
	readFileSync,
	realpathSync,
	statSync,
	writeFileSync,
} from "node:fs";
import { join } from "node:path";
import { run, which } from "../lib/run.mjs";
import { FILE_ASSOCIATIONS, URL_SCHEMES } from "./associations.mjs";

const OPEN_COMMAND = '$\\"$INSTDIR\\Risuko.exe$\\" $\\"%1$\\"';

export function isSameFile(a, b) {
	if (!existsSync(a) || !existsSync(b)) {
		return false;
	}
	const [left, right] = [a, b].map((path) => statSync(path, { bigint: true }));
	// Some Windows file systems report no inode
	if (left.ino === 0n || right.ino === 0n) {
		return realpathSync.native(a) === realpathSync.native(b);
	}
	return left.dev === right.dev && left.ino === right.ino;
}

export function escapeNsis(value) {
	return String(value)
		.replace(/\$/g, () => "$$")
		.replace(/"/g, () => '$\\"');
}

const classKey = (name) => `Software\\Classes\\${name}`;

const setValue = (key, name, value) =>
	`  WriteRegStr HKCU "${key}" "${name}" "${value}"`;

function handlerValues(key) {
	return [
		setValue(`${key}\\DefaultIcon`, "", "$INSTDIR\\Risuko.exe,0"),
		setValue(`${key}\\shell\\open\\command`, "", OPEN_COMMAND),
	];
}

// Removes a key only while its command still points at this install
function deleteOwnKey(key, label) {
	return [
		`  ReadRegStr $0 HKCU "${key}\\shell\\open\\command" ""`,
		`  StrCmp $0 '${OPEN_COMMAND}' 0 ${label}`,
		`  DeleteRegKey HKCU "${key}"`,
		`  ${label}:`,
	];
}

function registryScript() {
	const schemes = URL_SCHEMES.filter((scheme) => scheme !== "risuko");
	const extraProtocolsInstall = schemes.flatMap((scheme) => [
		setValue(classKey(scheme), "", `URL:${scheme} Protocol`),
		setValue(classKey(scheme), "URL Protocol", ""),
		...handlerValues(classKey(scheme)),
	]);
	const extraProtocolsUninstall = schemes.flatMap((scheme, index) =>
		deleteOwnKey(classKey(scheme), `skip_proto_${index}`),
	);
	const fileAssocsInstall = FILE_ASSOCIATIONS.flatMap(
		({ name, progId, extensions }) => [
			setValue(classKey(progId), "", name),
			...handlerValues(classKey(progId)),
			...extensions.flatMap((ext) => [
				setValue(classKey(`.${ext}`), "", progId),
				setValue(`${classKey(`.${ext}`)}\\OpenWithProgids`, progId, ""),
			]),
		],
	);
	const fileAssocsUninstall = FILE_ASSOCIATIONS.flatMap(
		({ progId, extensions }, index) => [
			...extensions.flatMap((ext) => [
				`  ReadRegStr $0 HKCU "${classKey(`.${ext}`)}" ""`,
				`  StrCmp $0 "${progId}" 0 +2`,
				`    DeleteRegValue HKCU "${classKey(`.${ext}`)}" ""`,
				`  DeleteRegValue HKCU "${classKey(`.${ext}`)}\\OpenWithProgids" "${progId}"`,
			]),
			...deleteOwnKey(classKey(progId), `skip_assoc_${index}`),
		],
	);
	return {
		EXTRA_PROTOCOLS_INSTALL: extraProtocolsInstall.join("\n"),
		EXTRA_PROTOCOLS_UNINSTALL: extraProtocolsUninstall.join("\n"),
		FILE_ASSOCS_INSTALL: fileAssocsInstall.join("\n"),
		FILE_ASSOCS_UNINSTALL: fileAssocsUninstall.join("\n"),
	};
}

const INSTALLER = join(
	import.meta.dirname,
	"../../crates/windows/installer.nsi",
);

export function renderNsisScript({
	template = readFileSync(INSTALLER, "utf8"),
	version,
	arch,
	binaryPath,
	licensePath,
	outFile,
	iconPath = "",
}) {
	const uninstall = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall";
	const vars = {
		...registryScript(),
		ARCH: escapeNsis(arch),
		BINARY: escapeNsis(binaryPath),
		ICONS: iconPath
			? `!define MUI_ICON "${escapeNsis(iconPath)}"\n!define MUI_UNICON "${escapeNsis(iconPath)}"`
			: "",
		LEGACY_KEY: `${uninstall}\\Risuko`,
		LICENSE: escapeNsis(licensePath),
		OUTPUT: escapeNsis(outFile),
		PROTOCOL_KEY: classKey("risuko"),
		UNINSTALL_KEY: `${uninstall}\\app.risuko.Risuko`,
		VERSION: escapeNsis(version),
	};
	return template.replace(/@([A-Z_]+)@/g, (_, key) => vars[key]);
}

function findMakensis() {
	const installed = "C:\\Program Files (x86)\\NSIS\\makensis.exe";
	if (which("makensis")) {
		return "makensis";
	}
	if (existsSync(installed)) {
		return installed;
	}
	throw new Error(`makensis not found on PATH or at ${installed}`);
}

export function bundleWindows({
	root,
	binaryPath,
	profileDir,
	bundleDir,
	version,
	arch,
	skipSystemTools,
}) {
	const portableDest = join(profileDir, "Risuko.exe");
	if (!isSameFile(binaryPath, portableDest)) {
		copyFileSync(binaryPath, portableDest);
	}
	const nsisDir = join(bundleDir, "nsis");
	mkdirSync(nsisDir, { recursive: true });
	const setupPath = join(nsisDir, `Risuko_${version}_${arch}-setup.exe`);
	const icon = join(root, "crates", "icons", "icon.ico");
	const nsisScriptPath = join(nsisDir, "installer.nsi");
	writeFileSync(
		nsisScriptPath,
		renderNsisScript({
			version,
			arch,
			binaryPath: portableDest,
			licensePath: join(root, "LICENSE"),
			outFile: setupPath,
			iconPath: existsSync(icon) ? icon : "",
		}),
	);
	if (!skipSystemTools) {
		run(findMakensis(), [nsisScriptPath]);
	}
	return { bundleDir, portableDest, setupPath, nsisScriptPath };
}
