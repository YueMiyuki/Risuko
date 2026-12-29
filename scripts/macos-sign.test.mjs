import assert from "node:assert/strict";
import { test } from "node:test";
import {
	codesignArgs,
	notaryCredentialArgs,
	parseNotaryResult,
} from "./macos-sign.mjs";

test("notary credentials are a keychain profile or a complete API key", () => {
	const key = {
		APPLE_API_KEY_PATH: "/k.p8",
		APPLE_API_KEY_ID: "ID",
		APPLE_API_ISSUER: "ISS",
	};
	assert.deepEqual(
		notaryCredentialArgs({ ...key, APPLE_NOTARY_PROFILE: "risuko-notary" }),
		["--keychain-profile", "risuko-notary"],
	);
	assert.deepEqual(notaryCredentialArgs(key), [
		"--key",
		"/k.p8",
		"--key-id",
		"ID",
		"--issuer",
		"ISS",
	]);
	assert.equal(notaryCredentialArgs({ ...key, APPLE_API_ISSUER: "" }), null);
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
