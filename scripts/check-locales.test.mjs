import assert from "node:assert/strict";
import { test } from "node:test";
import {
	checkLocales,
	compareLocale,
	flattenEntries,
	flattenKeys,
	placeholders,
} from "./check-locales.mjs";

function areas(object) {
	return new Map(
		Object.entries(object).map(([area, keys]) => [area, new Set(keys)]),
	);
}

function texts(object) {
	return new Map(
		Object.entries(object).map(([area, entries]) => [
			area,
			new Map(Object.entries(entries)),
		]),
	);
}

function keysOf(textAreas) {
	return new Map(
		[...textAreas].map(([area, entries]) => [area, new Set(entries.keys())]),
	);
}

const reference = areas({ app: ["a", "b", "c"], task: ["x", "y"] });

test("nested objects contribute dotted paths and other values are leaves", () => {
	assert.deepEqual(
		flattenKeys({
			plain: "text",
			outer: { inner: "text", deeper: { leaf: "text" } },
			list: ["one", "two"],
			nothing: null,
		}),
		["plain", "outer.inner", "outer.deeper.leaf", "list", "nothing"],
	);
	assert.deepEqual(flattenKeys({ inner: "text" }, "outer"), ["outer.inner"]);
});

test("keys the locale lacks are reported as missing", () => {
	const locale = areas({ app: ["a", "c"], task: ["y", "x"] });
	assert.deepEqual(compareLocale(reference, locale), {
		missing: ["app:b"],
		extra: [],
	});
});

test("a whole area absent from the locale counts every key as missing", () => {
	const locale = areas({ app: ["a", "b", "c"] });
	assert.deepEqual(compareLocale(reference, locale), {
		missing: ["task:x", "task:y"],
		extra: [],
	});
});

test("keys the reference lacks are reported as extra", () => {
	const locale = areas({ app: ["a", "b", "c", "z"], task: ["x", "y", "w"] });
	assert.deepEqual(compareLocale(reference, locale), {
		missing: [],
		extra: ["app:z", "task:w"],
	});
});

test("an area the reference lacks counts every key as extra", () => {
	const locale = areas({
		app: ["a", "b", "c"],
		task: ["x", "y"],
		share: ["q", "p"],
	});
	assert.deepEqual(compareLocale(reference, locale), {
		missing: [],
		extra: ["share:p", "share:q"],
	});
});

test("a required locale may not miss a key, others may", () => {
	const locales = new Map([
		["zh-CN", areas({ app: ["a"], task: ["x", "y"] })],
		["fr", areas({ app: ["a"] })],
	]);
	const { rows, failures } = checkLocales({
		reference,
		locales,
		complete: ["zh-CN", "zh-TW"],
	});
	assert.deepEqual(failures, [
		"zh-CN: 2 missing key(s)",
		"zh-TW: locale not found",
	]);
	assert.deepEqual(
		rows.map((row) => [row.tag, row.missing]),
		[
			["zh-CN", 2],
			["fr", 4],
		],
	);
});

test("extra keys fail in any locale and only five are listed", () => {
	const stray = ["k1", "k2", "k3", "k4", "k5", "k6"];
	const locales = new Map([["fr", areas({ app: ["a", ...stray] })]]);
	const { failures } = checkLocales({ reference, locales, complete: [] });
	assert.deepEqual(failures, [
		"fr: 6 key(s) not in en-US: app:k1, app:k2, app:k3, app:k4, app:k5",
	]);
});

test("coverage is the share of reference keys present, with one decimal", () => {
	const locales = new Map([
		["full", areas({ app: ["a", "b", "c"], task: ["x", "y"] })],
		["twoFifths", areas({ app: ["a"], task: ["x"] })],
		["threeFifths", areas({ app: ["a", "b", "c"], task: [] })],
		["none", areas({})],
	]);
	const { rows } = checkLocales({ reference, locales, baseline: {} });
	const coverage = Object.fromEntries(
		rows.map((row) => [row.tag, row.coverage]),
	);
	assert.deepEqual(coverage, {
		full: 100,
		twoFifths: 40,
		threeFifths: 60,
		none: 0,
	});
	assert.ok(rows.every((row) => row.total === 5));
});

test("coverage ignores extra keys", () => {
	const locales = new Map([
		["fr", areas({ app: ["a", "b", "z"], task: ["x"] })],
	]);
	const { rows } = checkLocales({ reference, locales, baseline: {} });
	assert.equal(rows[0].coverage, 60);
	assert.equal(rows[0].missing, 2);
	assert.equal(rows[0].extra, 1);
});

test("nested entries keep their texts under dotted paths", () => {
	assert.deepEqual(flattenEntries({ plain: "one", outer: { inner: "two" } }), [
		["plain", "one"],
		["outer.inner", "two"],
	]);
});

test("a string without placeholders has none", () => {
	assert.deepEqual(placeholders("Plain text { not one } {{}}"), []);
	assert.deepEqual(placeholders(undefined), []);
});

test("a single placeholder is found", () => {
	assert.deepEqual(placeholders("Hello {{name}}!"), ["name"]);
});

test("repeated placeholders are listed once and sorted", () => {
	assert.deepEqual(
		placeholders("{{size}} of {{total}} ({{size}}) for {{name}}"),
		["name", "size", "total"],
	);
});

test("whitespace inside the braces is ignored", () => {
	assert.deepEqual(placeholders("{{ count }} left, {{count}} done {{\tb }}"), [
		"b",
		"count",
	]);
});

const referenceTexts = texts({
	app: { a: "Hello {{name}}", b: "{{done}} of {{total}}", c: "Plain" },
	task: { x: "{{count}} tasks" },
});

test("a translation whose placeholders differ from English fails", () => {
	const localeTexts = texts({
		app: { a: "Hallo {{nom}}", b: "{{done}} von", c: "Einfach {{extra}}" },
		task: { x: "{{count}} Aufgaben" },
	});
	const { failures } = checkLocales({
		reference: keysOf(referenceTexts),
		locales: new Map([["de", keysOf(localeTexts)]]),
		complete: [],
		texts: {
			reference: referenceTexts,
			locales: new Map([["de", localeTexts]]),
		},
	});
	assert.deepEqual(failures, [
		"de: app:a placeholders differ (en-US: name; de: nom)",
		"de: app:b placeholders differ (en-US: done, total; de: done)",
		"de: app:c placeholders differ (en-US: none; de: extra)",
	]);
});

test("placeholders in a different order or repeated still match", () => {
	const localeTexts = texts({
		app: { a: "{{ name }}, {{name}}", b: "{{total}} : {{done}}" },
	});
	const { failures } = checkLocales({
		reference: keysOf(referenceTexts),
		locales: new Map([["de", keysOf(localeTexts)]]),
		complete: [],
		texts: {
			reference: referenceTexts,
			locales: new Map([["de", localeTexts]]),
		},
	});
	assert.deepEqual(failures, []);
});

test("placeholders are checked for required locales too", () => {
	const localeTexts = texts({ task: { x: "{{anzahl}} Aufgaben" } });
	const { failures } = checkLocales({
		reference: keysOf(referenceTexts),
		locales: new Map([["zh-CN", keysOf(localeTexts)]]),
		complete: [],
		texts: {
			reference: referenceTexts,
			locales: new Map([["zh-CN", localeTexts]]),
		},
	});
	assert.deepEqual(failures, [
		"zh-CN: task:x placeholders differ (en-US: count; zh-CN: anzahl)",
	]);
});
