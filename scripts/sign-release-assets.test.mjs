import assert from "node:assert/strict";
import {
	chmodSync,
	existsSync,
	mkdtempSync,
	readdirSync,
	readFileSync,
	rmSync,
	writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { delimiter, join } from "node:path";
import test from "node:test";

import {
	decodeSecretKey,
	encodeSignature,
	signReleaseAssets,
} from "./sign-release-assets.mjs";

const FAKE_MINISIGN = `#!/usr/bin/env node
const args = process.argv.slice(2);
const value = (flag) => args[args.indexOf(flag) + 1];
require("node:fs").writeFileSync(
	value("-x"),
	["untrusted comment: x", "sig", "trusted comment: " + value("-t"), "global"].join("\\n"),
);
`;

test("the secret key may be raw or base64", () => {
	const raw = "untrusted comment: key\nRWQ";
	assert.equal(decodeSecretKey(raw), `${raw}\n`);
	assert.equal(
		decodeSecretKey(Buffer.from(raw).toString("base64")),
		`${raw}\n`,
	);
	assert.throws(() => decodeSecretKey(""), /neither raw nor base64/);
	assert.throws(() => encodeSignature("not a signature"), /Invalid minisign/);
});

test("updater assets and the portable exe are signed, latest.json lists the updaters", {
	skip: process.platform === "win32",
}, () => {
	const dir = mkdtempSync(join(tmpdir(), "risuko-sign-"));
	const bin = mkdtempSync(join(tmpdir(), "risuko-sign-bin-"));
	const path = process.env.PATH;
	try {
		writeFileSync(join(bin, "minisign"), FAKE_MINISIGN);
		chmodSync(join(bin, "minisign"), 0o755);
		process.env.PATH = `${bin}${delimiter}${path}`;
		const signed = [
			"Risuko_1.2.3_darwin_arm64.app.tar.gz",
			"Risuko_1.2.3_linux_x64.AppImage",
			"Risuko_1.2.3_win32_ia32.setup.exe",
			"Risuko_1.2.3_win32_ia32.portable.exe",
		];
		for (const name of [...signed, "Risuko_1.2.3_darwin_arm64.dmg"]) {
			writeFileSync(join(dir, name), name);
		}
		const options = {
			secret: "untrusted comment: key\nRWQ",
			password: "p",
			version: "1.2.3",
			repo: "o/r",
		};

		const { platforms, version } = signReleaseAssets(dir, options);

		assert.equal(version, "1.2.3");
		assert.deepEqual(Object.keys(platforms), [
			"darwin-aarch64",
			"linux-x86_64",
			"windows-i686",
		]);
		assert.equal(
			platforms["windows-i686"].url,
			"https://github.com/o/r/releases/download/v1.2.3/Risuko_1.2.3_win32_ia32.setup.exe",
		);
		for (const name of signed) {
			assert.ok(existsSync(join(dir, `${name}.sig`)), name);
		}
		assert.equal(readdirSync(dir).length, signed.length * 2 + 1);
		assert.match(
			Buffer.from(platforms["linux-x86_64"].signature, "base64").toString(),
			/trusted comment: file:Risuko_1\.2\.3_linux_x64\.AppImage\tversion:1\.2\.3/,
		);
		assert.equal(
			readFileSync(join(dir, `${signed[1]}.sig`), "utf8"),
			`${platforms["linux-x86_64"].signature}\n`,
		);
	} finally {
		process.env.PATH = path;
		rmSync(dir, { recursive: true, force: true });
		rmSync(bin, { recursive: true, force: true });
	}
});
