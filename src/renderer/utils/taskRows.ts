export const TASK_LIST_KEYS = [
	"gid",
	"status",
	"kind",
	"totalLength",
	"completedLength",
	"downloadSpeed",
	"uploadSpeed",
	"uploadLength",
	"connections",
	"dir",
	"tag",
	"files",
	"errorCode",
	"errorMessage",
	"createdAt",
	"startAt",
	"scheduleMissed",
	"infoHash",
	"infoHashV2",
	"metaVersion",
	"bittorrent",
	"seeder",
	"numSeeders",
	"numPeers",
	"pieceLength",
	"numPieces",
	"ed2kLink",
	"m3u8Link",
	"usenetStage",
	"usenetWarning",
	"usenetRepairFailure",
	"mirrors",
];

export const TASK_LIST_LIGHT_KEYS = TASK_LIST_KEYS.filter(
	(key) => key !== "files",
);
export const LIGHT_REFRESH_FULL_EVERY = 20;
export const LIGHT_REFRESH_MAX_MISSING = 20;

const LIGHT_REFRESH_LISTS = new Set([
	"all",
	"waiting",
	"scheduled",
	"stopped",
	"completed",
]);

export function canRefreshLight({
	type,
	lastType,
	lightRefreshes,
}: {
	type: string;
	lastType: string | null;
	lightRefreshes: number;
}): boolean {
	return (
		LIGHT_REFRESH_LISTS.has(type) &&
		type === lastType &&
		lightRefreshes < LIGHT_REFRESH_FULL_EVERY
	);
}

export function mergeRowFiles<
	T extends { gid: string; status: string; files?: unknown },
>(
	previous: readonly T[],
	light: readonly T[],
): { rows: T[]; missing: string[] } {
	const held = new Map<string, T>();
	for (const row of previous) {
		if (Array.isArray(row.files)) {
			held.set(row.gid, row);
		}
	}
	const missing: string[] = [];
	const rows = light.map((row) => {
		if (Array.isArray(row.files)) {
			return row;
		}
		const old = held.get(row.gid);
		if (old && old.status === row.status) {
			return { ...row, files: old.files };
		}
		missing.push(row.gid);
		return row;
	});
	return { rows, missing };
}

export function fillRowFiles<T extends { gid: string; files?: unknown }>(
	rows: readonly T[],
	items: readonly ({ gid: string; files?: unknown } | null | undefined)[],
): T[] | null {
	const fetched = new Map<string, unknown>();
	for (const item of items) {
		if (item && Array.isArray(item.files)) {
			fetched.set(item.gid, item.files);
		}
	}
	const filled: T[] = [];
	for (const row of rows) {
		const files = Array.isArray(row.files) ? row.files : fetched.get(row.gid);
		if (!Array.isArray(files)) {
			return null;
		}
		filled.push(files === row.files ? row : { ...row, files });
	}
	return filled;
}

function deepEqual(a: unknown, b: unknown): boolean {
	if (a === b) {
		return true;
	}
	if (
		typeof a !== "object" ||
		typeof b !== "object" ||
		a === null ||
		b === null
	) {
		return false;
	}
	const isArrayA = Array.isArray(a);
	if (isArrayA !== Array.isArray(b)) {
		return false;
	}
	if (isArrayA) {
		const leftArr = a as unknown[];
		const rightArr = b as unknown[];
		const len = leftArr.length;
		if (len !== rightArr.length) {
			return false;
		}
		for (let i = 0; i < len; i++) {
			if (!deepEqual(leftArr[i], rightArr[i])) {
				return false;
			}
		}
		return true;
	}
	const left = a as Record<string, unknown>;
	const right = b as Record<string, unknown>;
	let leftCount = 0;
	for (const key in left) {
		if (!Object.hasOwn(left, key)) {
			continue;
		}
		leftCount += 1;
		if (!Object.hasOwn(right, key) || !deepEqual(left[key], right[key])) {
			return false;
		}
	}
	let rightCount = 0;
	for (const key in right) {
		if (Object.hasOwn(right, key)) {
			rightCount += 1;
		}
	}
	return leftCount === rightCount;
}

export function reuseUnchangedRows<T extends { gid: string }>(
	previous: readonly T[],
	next: readonly T[],
): T[] {
	if (previous === next) {
		return next as T[];
	}
	if (previous.length === 0) {
		return next as T[];
	}
	const byGid = new Map<string, T>();
	for (let i = 0; i < previous.length; i++) {
		const row = previous[i];
		byGid.set(row.gid, row);
	}
	let allSame = next.length === previous.length;
	const out = new Array<T>(next.length);
	for (let i = 0; i < next.length; i++) {
		const row = next[i];
		const old = byGid.get(row.gid);
		const picked = old && deepEqual(old, row) ? old : row;
		out[i] = picked;
		if (allSame && picked !== previous[i]) {
			allSame = false;
		}
	}
	return allSame ? (previous as T[]) : out;
}
