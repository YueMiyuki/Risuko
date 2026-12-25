#!/usr/bin/env node
import { readdirSync, readFileSync } from "node:fs";
import { basename, join } from "node:path";
import { ROOT } from "./lib/repo.mjs";
import { isMain } from "./lib/run.mjs";

export const LOCALES_DIR = join(ROOT, "src", "shared", "locales");
const COMPLETE_LOCALES = ["zh-CN", "zh-TW"];
export const REFERENCE = "en-US";

export function isPlainObject(value) {
	return value !== null && typeof value === "object" && !Array.isArray(value);
}

export function flattenEntries(object, prefix = "") {
	const entries = [];
	for (const [key, value] of Object.entries(object)) {
		const path = prefix ? `${prefix}.${key}` : key;
		if (isPlainObject(value)) {
			entries.push(...flattenEntries(value, path));
		} else {
			entries.push([path, value]);
		}
	}
	return entries;
}

export function flattenKeys(object, prefix = "") {
	return flattenEntries(object, prefix).map(([path]) => path);
}

export function placeholders(text) {
	if (typeof text !== "string") {
		return [];
	}
	const names = new Set();
	for (const match of text.matchAll(/\{\{\s*([^{}\s][^{}]*?)\s*\}\}/g)) {
		names.add(match[1]);
	}
	return [...names].sort();
}

function difference(from, against) {
	const result = [];
	for (const [area, keys] of from) {
		const other = against.get(area);
		for (const key of keys) {
			const manyKey = key.replace(/_one$/, "");
			if (!other?.has(key) && !(manyKey !== key && other?.has(manyKey))) {
				result.push(`${area}:${key}`);
			}
		}
	}
	return result.sort();
}

export function compareLocale(reference, locale) {
	return {
		missing: difference(reference, locale),
		extra: difference(locale, reference),
	};
}

function countKeys(areas) {
	let count = 0;
	for (const keys of areas.values()) {
		count += keys.size;
	}
	return count;
}

export function listOrNone(names) {
	return names.length > 0 ? names.join(", ") : "none";
}

function placeholderMismatches(tag, referenceTexts, localeTexts) {
	const failures = [];
	for (const [area, entries] of referenceTexts) {
		const translated = localeTexts.get(area);
		for (const [key, text] of entries) {
			if (!translated?.has(key)) {
				continue;
			}
			const expected = placeholders(text);
			const actual = placeholders(translated.get(key));
			if (expected.join("\n") !== actual.join("\n")) {
				failures.push(
					`${tag}: ${area}:${key} placeholders differ (${REFERENCE}: ${listOrNone(expected)}; ${tag}: ${listOrNone(actual)})`,
				);
			}
		}
	}
	return failures;
}

export function checkLocales({
	reference,
	locales,
	complete = COMPLETE_LOCALES,
	texts,
}) {
	const total = countKeys(reference);
	const rows = [];
	const failures = [];
	for (const [tag, areas] of locales) {
		const { missing, extra } = compareLocale(reference, areas);
		const coverage =
			total === 0
				? 100
				: Math.round(((total - missing.length) / total) * 1000) / 10;
		rows.push({
			tag,
			total,
			missing: missing.length,
			extra: extra.length,
			coverage,
		});
		if (extra.length > 0) {
			failures.push(
				`${tag}: ${extra.length} key(s) not in en-US: ${extra.slice(0, 5).join(", ")}`,
			);
		}
		const localeTexts = texts?.locales.get(tag);
		if (localeTexts) {
			failures.push(
				...placeholderMismatches(tag, texts.reference, localeTexts),
			);
		}
	}
	for (const tag of complete) {
		const row = rows.find((candidate) => candidate.tag === tag);
		if (!row) {
			failures.push(`${tag}: locale not found`);
		} else if (row.missing > 0) {
			failures.push(`${tag}: ${row.missing} missing key(s)`);
		}
	}
	return { rows, failures };
}

export function loadLocaleObjects(dir) {
	const jsonFiles = readdirSync(dir)
		.sort()
		.filter((file) => file.endsWith(".json"));
	return new Map(
		jsonFiles.map((file) => [
			basename(file, ".json"),
			JSON.parse(readFileSync(join(dir, file), "utf8")),
		]),
	);
}

export function keysByArea(objects) {
	return new Map(
		[...objects].map(([area, object]) => [area, new Set(flattenKeys(object))]),
	);
}

export function textsByArea(objects) {
	return new Map(
		[...objects].map(([area, object]) => [
			area,
			new Map(flattenEntries(object)),
		]),
	);
}

function formatTable(rows) {
	const header = ["locale", "coverage", "missing", "extra"];
	const lines = [
		header,
		...[...rows]
			.sort((a, b) => b.coverage - a.coverage || a.tag.localeCompare(b.tag))
			.map((row) => [
				row.tag,
				`${row.coverage.toFixed(1)}%`,
				String(row.missing),
				String(row.extra),
			]),
	];
	const widths = header.map((_, column) =>
		Math.max(...lines.map((line) => line[column].length)),
	);
	return lines
		.map((line) =>
			line
				.map((cell, column) => cell.padEnd(widths[column]))
				.join("  ")
				.trimEnd(),
		)
		.join("\n");
}

function main() {
	const tags = readdirSync(LOCALES_DIR, { withFileTypes: true })
		.filter((entry) => entry.isDirectory() && entry.name !== REFERENCE)
		.map((entry) => entry.name)
		.sort();
	const referenceObjects = loadLocaleObjects(join(LOCALES_DIR, REFERENCE));
	const tagObjects = tags.map((tag) =>
		loadLocaleObjects(join(LOCALES_DIR, tag)),
	);
	const reference = keysByArea(referenceObjects);
	const locales = new Map();
	const texts = {
		reference: textsByArea(referenceObjects),
		locales: new Map(),
	};
	for (let i = 0; i < tags.length; i++) {
		const tag = tags[i];
		const objects = tagObjects[i];
		locales.set(tag, keysByArea(objects));
		texts.locales.set(tag, textsByArea(objects));
	}
	const { rows, failures } = checkLocales({ reference, locales, texts });
	console.log(formatTable(rows));
	for (const failure of failures) {
		console.error(failure);
	}
	if (failures.length > 0) {
		process.exitCode = 1;
	}
}

if (isMain(import.meta)) {
	main();
}
