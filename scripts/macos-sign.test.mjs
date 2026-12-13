import assert from "node:assert/strict";
import { test } from "node:test";
import {
	codesignArgs,
	isDiskImage,
	isStapleable,
	notaryCredentialArgs,
	parseNotaryResult,
	signingIdentity,
} from "./macos-sign.mjs";

test("signingIdentity trims and defaults to empty", () => {
	assert.equal(signingIdentity({}), "");
	assert.equal(
		signingIdentity({
			APPLE_SIGNING_IDENTITY: "  Developer ID Application: A (T)  ",
		}),
		"Developer ID Application: A (T)",
	);
});

test("notaryCredentialArgs prefers a keychain profile", () => {
	assert.deepEqual(
		notaryCredentialArgs({
			APPLE_NOTARY_PROFILE: "risuko-notary",
			APPLE_API_KEY_PATH: "/k.p8",
			APPLE_API_KEY_ID: "ID",
			APPLE_API_ISSUER: "ISS",
		}),
		["--keychain-profile", "risuko-notary"],
	);
});

test("notaryCredentialArgs uses a complete API key", () => {
	assert.deepEqual(
		notaryCredentialArgs({
			APPLE_API_KEY_PATH: "/k.p8",
			APPLE_API_KEY_ID: "ID",
			APPLE_API_ISSUER: "ISS",
		}),
		["--key", "/k.p8", "--key-id", "ID", "--issuer", "ISS"],
	);
});

test("notaryCredentialArgs returns null for missing or partial credentials", () => {
	assert.equal(notaryCredentialArgs({}), null);
	assert.equal(
		notaryCredentialArgs({
			APPLE_API_KEY_PATH: "/k.p8",
			APPLE_API_KEY_ID: "ID",
		}),
		null,
	);
	assert.equal(notaryCredentialArgs({ APPLE_NOTARY_PROFILE: "  " }), null);
});

test("codesignArgs signs ad-hoc without an identity", () => {
	assert.deepEqual(codesignArgs("/x/Risuko.app", ""), [
		"--force",
		"--deep",
		"--sign",
		"-",
		"/x/Risuko.app",
	]);
});

test("codesignArgs uses the hardened runtime for code but not disk images", () => {
	assert.deepEqual(codesignArgs("/x/Risuko.app", "Dev ID"), [
		"--force",
		"--options",
		"runtime",
		"--timestamp",
		"--sign",
		"Dev ID",
		"/x/Risuko.app",
	]);
	assert.deepEqual(codesignArgs("/x/Risuko_1.0.0_arm64.dmg", "Dev ID"), [
		"--force",
		"--timestamp",
		"--sign",
		"Dev ID",
		"/x/Risuko_1.0.0_arm64.dmg",
	]);
});

test("isDiskImage and isStapleable classify artifacts", () => {
	assert.equal(isDiskImage("/x/a.DMG"), true);
	assert.equal(isDiskImage("/x/Risuko.app"), false);
	assert.equal(isStapleable("/x/Risuko.app"), true);
	assert.equal(isStapleable("/x/Risuko.app/"), true);
	assert.equal(isStapleable("/x/a.dmg"), true);
	assert.equal(isStapleable("/x/a.pkg"), true);
	assert.equal(isStapleable("/x/risuko"), false);
	assert.equal(isStapleable("/x/a.zip"), false);
});

test("parseNotaryResult reads a JSON result", () => {
	assert.deepEqual(
		parseNotaryResult(
			'{"id":"abc","status":"Accepted","message":"Processing complete"}\n',
		),
		{ id: "abc", status: "Accepted" },
	);
});

test("parseNotaryResult takes the last JSON line after progress output", () => {
	assert.deepEqual(
		parseNotaryResult(
			'Waiting...\n{"id":"abc","status":"In Progress"}\n{"id":"abc","status":"Invalid"}',
		),
		{ id: "abc", status: "Invalid" },
	);
});

test("parseNotaryResult returns an empty result for unreadable output", () => {
	assert.deepEqual(parseNotaryResult(""), { id: "", status: "" });
	assert.deepEqual(parseNotaryResult("Error: HTTP 401"), {
		id: "",
		status: "",
	});
	assert.deepEqual(parseNotaryResult(undefined), { id: "", status: "" });
});
