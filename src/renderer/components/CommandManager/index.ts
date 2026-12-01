import logger from "@shared/utils/logger";
import CommandEmitter from "./CommandEmitter";

export default class CommandManager extends CommandEmitter {
	private commands: Record<string, (...args: unknown[]) => unknown>;
	constructor() {
		super();

		this.commands = {};
	}

	register(id: string, fn: (...args: unknown[]) => unknown) {
		if (this.commands[id]) {
			logger.log(
				`[Risuko] Attempting to register an already-registered command: ${id}`,
			);
			return null;
		}
		if (!id || !fn) {
			logger.error(
				"[Risuko] Attempting to register a command with a missing id, or command function.",
			);
			return null;
		}
		this.commands[id] = fn;
	}

	execute(id: string, ...args: unknown[]) {
		const fn = this.commands[id];
		return fn ? fn(...args) : false;
	}
}
