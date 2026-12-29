import assert from "node:assert/strict";
import crypto from "node:crypto";
import { createRequire } from "node:module";
import test from "node:test";

const require = createRequire(import.meta.url);
const {
	getPlatformEntry,
	isLegacySignatureRelease,
	signatureMetadataMismatch,
	verifySignature,
} = require("../packages/risuko-app/bin.js");

function makeMinisignKeypair() {
	const { publicKey, privateKey } = crypto.generateKeyPairSync("ed25519");
	const jwk = publicKey.export({ format: "jwk" });
	const rawPub = Buffer.from(jwk.x, "base64url");
	const keyId = Buffer.from([1, 2, 3, 4, 5, 6, 7, 8]);
	const pubBytes = Buffer.concat([Buffer.from("Ed"), keyId, rawPub]);
	return {
		privateKey,
		keyId,
		pubkey: pubBytes.toString("base64"),
	};
}

function signPayload(payload, trustedComment, keypair) {
	const blake2b = crypto.createHash("blake2b512").update(payload).digest();
	const rawSig = crypto.sign(null, blake2b, keypair.privateKey);
	const sigLine = Buffer.concat([
		Buffer.from("ED"),
		keypair.keyId,
		rawSig,
	]).toString("base64");
	const globalSig = crypto
		.sign(
			null,
			Buffer.concat([rawSig, Buffer.from(trustedComment)]),
			keypair.privateKey,
		)
		.toString("base64");
	const rawText = [
		"untrusted comment: signature from test key",
		sigLine,
		`trusted comment: ${trustedComment}`,
		globalSig,
	].join("\n");
	return {
		blake2b,
		sig: Buffer.from(rawText, "utf8").toString("base64"),
	};
}

test("Windows on ARM downloads the x64 build, which is the one published", () => {
	const host = { platform: "win32", arch: "arm64" };
	assert.equal(
		getPlatformEntry("2.1.0", host).asset,
		"Risuko_2.1.0_win32_x64.portable.exe",
	);
});

test("isLegacySignatureRelease classifies <= 1.3.0 as legacy and > 1.3.0 as strict", () => {
	assert.equal(isLegacySignatureRelease("1.0.1"), true);
	assert.equal(isLegacySignatureRelease("1.2.5"), true);
	assert.equal(isLegacySignatureRelease("1.3.0-rc.1"), true);
	assert.equal(isLegacySignatureRelease("1.3.0"), true);
	assert.equal(isLegacySignatureRelease("1.3.1"), false);
	assert.equal(isLegacySignatureRelease("1.4.0-alpha.1"), false);
	assert.equal(isLegacySignatureRelease("1.4.0"), false);
});

test("verifySignature accepts historical v1.0.1-v1.3.0 releases whose file differs from canonical asset name when version matches", () => {
	const kp = makeMinisignKeypair();
	const assetName = "Risuko_1.3.0_darwin_arm64.app.tar.gz";
	const { blake2b, sig } = signPayload(
		Buffer.from("bundle"),
		"timestamp:1700000000\tfile:Risuko.app.tar.gz\tversion:1.3.0",
		kp,
	);
	assert.doesNotThrow(() =>
		verifySignature(blake2b, sig, assetName, "1.3.0", kp.pubkey),
	);
	assert.throws(
		() => verifySignature(blake2b, sig, assetName, "1.2.0", kp.pubkey),
		/belongs to a different release/,
	);
});

test("verifySignature enforces canonical asset name for releases > 1.3.0", () => {
	const kp = makeMinisignKeypair();
	const assetName = "Risuko_1.4.0_darwin_arm64.app.tar.gz";

	const good = signPayload(
		Buffer.from("bundle"),
		`file:${assetName}\tversion:1.4.0`,
		kp,
	);
	assert.doesNotThrow(() =>
		verifySignature(good.blake2b, good.sig, assetName, "1.4.0", kp.pubkey),
	);

	const noVersion = signPayload(Buffer.from("bundle"), `file:${assetName}`, kp);
	assert.doesNotThrow(() =>
		verifySignature(
			noVersion.blake2b,
			noVersion.sig,
			assetName,
			"1.4.0",
			kp.pubkey,
		),
	);

	const wrongFile = signPayload(
		Buffer.from("bundle"),
		"file:Risuko.app.tar.gz\tversion:1.4.0",
		kp,
	);
	assert.throws(
		() =>
			verifySignature(
				wrongFile.blake2b,
				wrongFile.sig,
				assetName,
				"1.4.0",
				kp.pubkey,
			),
		/belongs to a different release/,
	);

	const wrongVersion = signPayload(
		Buffer.from("bundle"),
		`file:${assetName}\tversion:1.3.9`,
		kp,
	);
	assert.throws(
		() =>
			verifySignature(
				wrongVersion.blake2b,
				wrongVersion.sig,
				assetName,
				"1.4.0",
				kp.pubkey,
			),
		/belongs to a different release/,
	);
});

test("signatureMetadataMismatch falls back to file check on legacy releases without version field", () => {
	assert.equal(
		signatureMetadataMismatch(
			{ file: "Risuko_1.1.0_linux_x64.AppImage" },
			"Risuko_1.1.0_linux_x64.AppImage",
			"1.1.0",
		),
		false,
	);
	assert.equal(
		signatureMetadataMismatch(
			{ file: "other.AppImage" },
			"Risuko_1.1.0_linux_x64.AppImage",
			"1.1.0",
		),
		true,
	);
});
