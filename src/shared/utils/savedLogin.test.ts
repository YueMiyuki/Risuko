import assert from "node:assert/strict";
import { test } from "node:test";
import type { SinkConfig, UploadSinkRecord } from "../types/upload.ts";
import {
	sameLoginServer,
	savedLoginFits,
	savedLogins,
	savedLoginsFor,
} from "./savedLogin.ts";

type Sftp = Extract<SinkConfig, { kind: "sftp" }>;

const sftp = (host = "nas.example", port = 22): Sftp => ({
	kind: "sftp",
	host,
	port,
	username: "alice",
});

const ftp = (secure = false, username = "bob"): SinkConfig => ({
	kind: "ftp",
	host: "files.example",
	port: 21,
	username,
	secure,
});

const sink = (id: string, label: string, config: SinkConfig) =>
	({ id, label, config, postAction: "keep", createdAt: 0 }) as UploadSinkRecord;

test("a saved login fits only links to its own server", () => {
	assert.equal(savedLoginFits(sftp(), "sftp://NAS.example/file.bin"), true);
	assert.equal(
		savedLoginFits(sftp(), " sftp://nas.example:22/file.bin "),
		true,
	);
	for (const elsewhere of [
		"sftp://other.example/file.bin",
		"sftp://nas.example:2222/file.bin",
		"sftp://nas.example.evil.test/file.bin",
		"ftp://nas.example/file.bin",
		"https://nas.example/file.bin",
		"not a link",
	]) {
		assert.equal(savedLoginFits(sftp(), elsewhere), false, elsewhere);
	}
	assert.equal(
		savedLoginFits(sftp("nas.example", 2222), "sftp://nas.example:2222/a"),
		true,
	);
});

test("a link that names its own login is left alone", () => {
	assert.equal(savedLoginFits(sftp(), "sftp://carol@nas.example/a"), false);
	assert.equal(savedLoginFits(sftp(), "sftp://carol:x@nas.example/a"), false);
});

test("an encrypted FTP login is not offered for a plain link", () => {
	assert.equal(savedLoginFits(ftp(), "ftp://files.example/a"), true);
	assert.equal(savedLoginFits(ftp(), "ftps://files.example/a"), true);
	assert.equal(savedLoginFits(ftp(), "sftp://files.example/a"), false);
	assert.equal(savedLoginFits(ftp(true), "ftp://files.example/a"), false);
	assert.equal(savedLoginFits(ftp(true), "ftps://files.example/a"), true);
	assert.equal(savedLoginFits(ftp(false, ""), "ftp://files.example/a"), false);
});

test("an FTP login is not offered for another port of the same host", () => {
	assert.equal(savedLoginFits(ftp(), "ftp://files.example:21/a"), true);
	assert.equal(savedLoginFits(ftp(), "ftps://files.example:990/a"), true);
	assert.equal(savedLoginFits(ftp(), "ftp://files.example:2121/a"), false);
	assert.equal(savedLoginFits(ftp(), "ftps://files.example:8990/a"), false);
	const odd = { ...ftp(), port: 2121 } as SinkConfig;
	assert.equal(savedLoginFits(odd, "ftp://files.example:2121/a"), true);
	assert.equal(savedLoginFits(odd, "ftp://files.example/a"), false);
});

test("only FTP and SFTP destinations with a user name are saved logins", () => {
	const sinks = [
		sink("a", "NAS", sftp()),
		sink("b", "", ftp(true)),
		sink("c", "Anonymous", ftp(false, "")),
		sink("d", "Bucket", {
			kind: "s3",
			endpoint: "https://s3.example",
			region: "r",
			bucket: "b",
			accessKeyId: "k",
		} as SinkConfig),
		sink("e", "Odd port", sftp("nas.example", 2222)),
	];
	assert.deepEqual(savedLogins(sinks), [
		{ id: "a", label: "NAS", protocol: "sftp", account: "alice@nas.example" },
		{
			id: "b",
			label: "files.example",
			protocol: "ftps",
			account: "bob@files.example",
		},
		{
			id: "e",
			label: "Odd port",
			protocol: "sftp",
			account: "alice@nas.example:2222",
		},
	]);
	assert.deepEqual(
		savedLoginsFor(sinks, ["https://x.example/a", "sftp://nas.example/b"]).map(
			(login) => login.id,
		),
		["a"],
	);
	assert.deepEqual(savedLoginsFor(sinks, []), []);
});

test("a login is reused only for the same server and user", () => {
	assert.equal(sameLoginServer(sftp(), { ...sftp(), username: "" }), true);
	assert.equal(sameLoginServer(sftp(), sftp("NAS.example.")), true);
	assert.equal(sameLoginServer(sftp(), sftp("other.example")), false);
	assert.equal(sameLoginServer(sftp(), sftp("nas.example", 2222)), false);
	assert.equal(
		sameLoginServer(sftp(), { ...sftp(), username: "mallory" }),
		false,
	);
	assert.equal(sameLoginServer(sftp(), ftp()), false);
	assert.equal(sameLoginServer(ftp(true), ftp(false)), false);
	assert.equal(sameLoginServer(ftp(false), ftp(true)), true);
	assert.equal(
		sameLoginServer(ftp(), { ...ftp(), port: 990 } as SinkConfig),
		true,
	);
	assert.equal(
		sameLoginServer(ftp(), { ...ftp(), port: 2121 } as SinkConfig),
		false,
	);
});
