import { spawn, spawnSync } from "node:child_process";
import { accessSync, constants, realpathSync, statSync } from "node:fs";
import { delimiter, join } from "node:path";
import { fileURLToPath } from "node:url";

export function isMain(meta, entry = process.argv[1]) {
	try {
		return realpathSync(entry) === realpathSync(fileURLToPath(meta.url));
	} catch {
		return false;
	}
}

export function run(command, args, { env = process.env, input, cwd } = {}) {
	const result = spawnSync(command, args, {
		stdio: input === undefined ? "inherit" : ["pipe", "inherit", "inherit"],
		env,
		input,
		cwd,
		shell: needsShell(command),
	});
	if (result.error) {
		throw result.error;
	}
	if (result.status !== 0) {
		throw new Error(`${command} exited with status ${result.status}`);
	}
}

export function capture(command, args, env = process.env) {
	const result = spawnSync(command, args, { encoding: "utf8", env });
	return result.status === 0 ? result.stdout.trim() : "";
}

export function which(command, env = process.env, platform = process.platform) {
	const names = platform === "win32" ? [`${command}.exe`, command] : [command];
	for (const dir of (env.PATH ?? env.Path ?? "").split(delimiter)) {
		for (const name of dir ? names : []) {
			const candidate = join(dir, name);
			try {
				accessSync(candidate, constants.X_OK);
				if (statSync(candidate).isFile()) {
					return candidate;
				}
			} catch {}
		}
	}
	return "";
}

function needsShell(command) {
	return process.platform === "win32" && /\.(cmd|bat)$/i.test(command);
}

export function handOver(command, args, env, onSuccess) {
	const child = spawn(command, args, {
		stdio: "inherit",
		env,
		shell: needsShell(command),
	});
	child.on("error", (error) => {
		console.error(error.message);
		process.exit(1);
	});
	child.on("exit", (code, signal) => {
		if (signal) {
			process.kill(process.pid, signal);
			return;
		}
		if (code === 0) {
			onSuccess?.();
		}
		process.exit(code ?? 1);
	});
}
