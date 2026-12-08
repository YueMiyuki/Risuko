import assert from "node:assert/strict";
import {
	mkdirSync,
	mkdtempSync,
	readdirSync,
	readFileSync,
	rmSync,
	writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { loadLocaleObjects } from "./check-locales.mjs";
import {
	applyLocale,
	exportLocale,
	formatApplyWrittenMessage,
	missingTranslations,
	validateTranslations,
} from "./locale-tool.mjs";

const REFERENCE_FILES = {
	"app.json": `${JSON.stringify(
		{
			yes: "Yes",
			no: "No",
			"quit-app": "Quit {{name}}",
		},
		null,
		"\t",
	)}\n`,
	"share.json": `${JSON.stringify({ title: "Share" }, null, "\t")}\n`,
	"task.json": `${JSON.stringify(
		{
			start: "Start",
			status: { active: "Active", done: "Done" },
			count: "{{count}} tasks",
		},
		null,
		"\t",
	)}\n`,
};

const FRENCH_FILES = {
	"app.json": `${JSON.stringify({ no: "Non", yes: "Oui" }, null, "\t")}\n`,
	"task.json": `${JSON.stringify(
		{
			status: { done: "Terminé" },
			start: "Démarrer",
		},
		null,
		"\t",
	)}\n`,
};

function makeLocales(overrides = {}) {
	const root = mkdtempSync(join(tmpdir(), "locale-tool-"));
	const locales = { "en-US": REFERENCE_FILES, fr: FRENCH_FILES, ...overrides };
	for (const [tag, files] of Object.entries(locales)) {
		mkdirSync(join(root, tag));
		for (const [name, content] of Object.entries(files)) {
			writeFileSync(join(root, tag, name), content);
		}
	}
	return root;
}

function snapshot(dir) {
	return Object.fromEntries(
		readdirSync(dir)
			.sort()
			.map((name) => [name, readFileSync(join(dir, name), "utf8")]),
	);
}

async function withLocales(overrides, run) {
	const root = makeLocales(overrides);
	try {
		await run(root);
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
}

function objectsOf(dir) {
	return Object.fromEntries(loadLocaleObjects(dir));
}

test("export lists missing keys in reference order with nested keys and missing areas", async () => {
	await withLocales({}, async (root) => {
		const missing = await exportLocale(root, "fr");
		assert.deepEqual(Object.entries(missing), [
			["app:quit-app", "Quit {{name}}"],
			["share:title", "Share"],
			["task:status.active", "Active"],
			["task:count", "{{count}} tasks"],
		]);
	});
});

test("missing translations come out in reference order", () => {
	const reference = new Map([
		[
			"b",
			new Map([
				["z", "Z"],
				["y.x", "X"],
			]),
		],
		["a", new Map([["k", "K"]])],
	]);
	const locale = new Map([["b", new Set(["z"])]]);
	assert.deepEqual(Object.entries(missingTranslations(reference, locale)), [
		["b:y.x", "X"],
		["a:k", "K"],
	]);
});

test("apply merges translations in English key order and creates missing JSON areas", async () => {
	await withLocales({}, async (root) => {
		const result = await applyLocale(root, "fr", {
			"app:yes": "Ouais",
			"app:quit-app": "Quitter {{name}}",
			"share:title": "Partager",
			"task:status.active": "Actif",
			"task:count": "{{count}} tâches",
		});
		assert.deepEqual(result.problems, []);
		assert.equal(result.applied, 4);
		assert.equal(result.kept, 1);
		assert.equal(
			formatApplyWrittenMessage("fr", result),
			"fr: wrote 3 JSON area file(s); run pnpm fmt",
		);

		const dir = join(root, "fr");
		assert.deepEqual(Object.keys(snapshot(dir)), [
			"app.json",
			"share.json",
			"task.json",
		]);
		const objects = objectsOf(dir);
		assert.deepEqual(objects, {
			app: { yes: "Oui", no: "Non", "quit-app": "Quitter {{name}}" },
			share: { title: "Partager" },
			task: {
				start: "Démarrer",
				status: { active: "Actif", done: "Terminé" },
				count: "{{count}} tâches",
			},
		});
		assert.deepEqual(Object.keys(objects.app), ["yes", "no", "quit-app"]);
		assert.deepEqual(await exportLocale(root, "fr"), {});
	});
});

test("apply keeps existing translations unless told to overwrite", async () => {
	await withLocales({}, async (root) => {
		const kept = await applyLocale(root, "fr", {
			"app:yes": "Ouais",
			"task:count": "{{count}} tâches",
		});
		assert.deepEqual(kept.problems, []);
		assert.equal(kept.applied, 1);
		assert.equal(kept.kept, 1);
		let objects = objectsOf(join(root, "fr"));
		assert.equal(objects.app.yes, "Oui");
		assert.equal(objects.task.count, "{{count}} tâches");

		const replaced = await applyLocale(
			root,
			"fr",
			{ "app:yes": "Ouais" },
			{ overwrite: true },
		);
		assert.deepEqual(replaced.problems, []);
		assert.equal(replaced.applied, 1);
		assert.equal(replaced.kept, 0);
		objects = objectsOf(join(root, "fr"));
		assert.equal(objects.app.yes, "Ouais");
		assert.equal(objects.app.no, "Non");
	});
});

test("apply refuses unknown keys, empty values and placeholder mismatches without writing", async () => {
	await withLocales({}, async (root) => {
		const dir = join(root, "fr");
		const before = snapshot(dir);
		const result = await applyLocale(root, "fr", {
			"app:nope": "x",
			"task:status": "x",
			"no-colon": "x",
			"app:yes": "",
			"app:no": "   ",
			"task:start": 3,
			"app:quit-app": "Quitter",
			"task:count": "{{nombre}} tâches",
			"share:title": "Partager",
		});
		assert.deepEqual(result.problems, [
			"app:nope: not a key in en-US",
			"task:status: not a key in en-US",
			"no-colon: not a key in en-US",
			"app:yes: must be a non-empty string",
			"app:no: must be a non-empty string",
			"task:start: must be a non-empty string",
			"app:quit-app: placeholders differ (en-US: name; translation: none)",
			"task:count: placeholders differ (en-US: count; translation: nombre)",
		]);
		assert.deepEqual(snapshot(dir), before);
	});
});

test("apply refuses a translations file that is not an object", async () => {
	await withLocales({}, async (root) => {
		const before = snapshot(join(root, "fr"));
		const result = await applyLocale(root, "fr", ["app:yes", "Oui"]);
		assert.deepEqual(result.problems, [
			"the translations file must hold one JSON object",
		]);
		assert.deepEqual(snapshot(join(root, "fr")), before);
	});
});

test("apply refuses unknown keys or area files without writing", async () => {
	await withLocales(
		{
			fr: {
				...FRENCH_FILES,
				"app.json": `${JSON.stringify({ yes: "Oui", old: "Vieux" }, null, "\t")}\n`,
				"extra.json": "{}\n",
			},
		},
		async (root) => {
			const dir = join(root, "fr");
			const before = snapshot(dir);
			const result = await applyLocale(root, "fr", {
				"share:title": "Partager",
			});
			assert.deepEqual(result.problems, [
				"fr/extra.json: not an en-US area",
				"fr: app:old is not in en-US",
			]);
			assert.deepEqual(snapshot(dir), before);
		},
	);
});

test("apply refuses the reference and unknown locales", async () => {
	await withLocales({}, async (root) => {
		const before = snapshot(join(root, "en-US"));
		assert.deepEqual((await applyLocale(root, "en-US", {})).problems, [
			"en-US is the reference locale",
		]);
		assert.deepEqual((await applyLocale(root, "xx", {})).problems, [
			"xx: no such locale",
		]);
		assert.deepEqual(snapshot(join(root, "en-US")), before);
		await assert.rejects(exportLocale(root, "../fr"), /no such locale/);
	});
});

test("apply with nothing to add only puts keys into English order", async () => {
	await withLocales({}, async (root) => {
		const dir = join(root, "fr");
		const before = objectsOf(dir);
		const result = await applyLocale(root, "fr", {});
		assert.deepEqual(result.problems, []);
		assert.equal(result.applied, 0);
		const after = objectsOf(dir);
		assert.deepEqual(after, before);
		assert.deepEqual(Object.keys(after.app), ["yes", "no"]);
		assert.deepEqual(Object.keys(after.task), ["start", "status"]);
		assert.deepEqual(Object.keys(snapshot(dir)), ["app.json", "task.json"]);
	});
});

test("validation reports every offending key against the reference texts", () => {
	const reference = new Map([["app", new Map([["a", "{{x}} and {{y}}"]])]]);
	assert.deepEqual(
		validateTranslations(reference, {
			"app:a": "{{y}} et {{x}}",
		}),
		[],
	);
	assert.deepEqual(
		validateTranslations(reference, { "app:a": "{{x}}", "app:b": "b" }),
		[
			"app:a: placeholders differ (en-US: x, y; translation: x)",
			"app:b: not a key in en-US",
		],
	);
});
