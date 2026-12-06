#!/usr/bin/env node
const { spawn } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const { join } = require("node:path");

const { platform, arch } = process;

const platformArchMap = {
	android: {
		arm: ["@risuko/cli-android-arm", "risuko"],
		arm64: ["@risuko/cli-android-arm64", "risuko"],
		ia32: ["@risuko/cli-android-ia32", "risuko"],
		x64: ["@risuko/cli-android-x64", "risuko"],
	},
	darwin: {
		arm64: ["@risuko/cli-darwin-arm64", "risuko"],
		x64: ["@risuko/cli-darwin-x64", "risuko"],
	},
	linux: {
		arm64: ["@risuko/cli-linux-arm64-gnu", "risuko"],
		x64: ["@risuko/cli-linux-x64-gnu", "risuko"],
	},
	win32: {
		arm64: ["@risuko/cli-win32-arm64-msvc", "risuko.exe"],
		x64: ["@risuko/cli-win32-x64-msvc", "risuko.exe"],
	},
};

function getBinaryPath(
	targetPlatform = platform,
	targetArch = arch,
	{
		resolvePackage = (specifier) => require.resolve(specifier),
		existsSync = fs.existsSync,
		baseDir = __dirname,
	} = {},
) {
	const platformPackages = platformArchMap[targetPlatform];
	if (!platformPackages) {
		throw new Error(`Unsupported platform: ${targetPlatform}`);
	}

	const entry = platformPackages[targetArch];
	if (!entry) {
		throw new Error(
			`Unsupported architecture: ${targetPlatform}-${targetArch}`,
		);
	}

	const [packageName, binaryName] = entry;

	try {
		const packageDir = resolvePackage(`${packageName}/package.json`);
		return join(packageDir, "..", binaryName);
	} catch {
		const npmDir = packageName.replace(/^@risuko\/cli-/, "");
		const localPath = join(baseDir, "npm", npmDir, binaryName);
		if (existsSync(localPath)) {
			return localPath;
		}

		throw new Error(
			`Failed to find binary for ${targetPlatform}-${targetArch}.\n` +
				`Package ${packageName} is not installed.\n` +
				`Run: npm install ${packageName}`,
		);
	}
}

function main() {
	let binaryPath;
	try {
		binaryPath = getBinaryPath();
	} catch (error) {
		console.error(error.message);
		process.exit(1);
	}

	const child = spawn(binaryPath, process.argv.slice(2), {
		stdio: "inherit",
		env: process.env,
	});

	for (const sig of ["SIGTERM", "SIGHUP"]) {
		process.on(sig, () => {
			child.kill(sig);
		});
	}
	process.on("SIGINT", () => {
		if (platform !== "win32") {
			child.kill("SIGINT");
		}
	});

	child.on("error", (error) => {
		console.error(error.message);
		process.exit(1);
	});

	child.on("exit", (code, signal) => {
		if (signal) {
			process.exit(128 + (os.constants.signals[signal] || 0));
		}
		process.exit(code ?? 1);
	});
}

if (require.main === module) {
	main();
} else {
	module.exports = { getBinaryPath, platformArchMap };
}
