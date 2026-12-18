import assert from "node:assert/strict";
import {
	chmodSync,
	existsSync,
	mkdtempSync,
	rmSync,
	statSync,
	symlinkSync,
	writeFileSync,
} from "node:fs";
import http from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import {
	Engine,
	median,
	openWorkspace,
	parseCase,
	parseRange,
	parseUsage,
	serveRequest,
	shapeLink,
	smallBody,
	trackerReply,
	writeBlob,
} from "./bench-downloads.mjs";

const scratch = () => mkdtempSync(join(tmpdir(), "bench-test-"));

test("cases name a kind, a size and a number of seeds", () => {
	const spec = {
		name: "bt:256:4",
		kind: "bt",
		size: 256,
		seeds: 4,
		warm: false,
	};
	assert.deepEqual(parseCase("bt:256:4"), spec);
	assert.equal(parseCase("http:10240").size, 10240);
	assert.equal(parseCase("cli:warm").warm, true);
	const bad = ["ftp:1", "http:big", "bt:1:0", "cli:hot"];
	bad.push("queue:1.5", "http:0.5", "bt:1:1.5", "http:1e400");
	for (const text of bad) {
		assert.throws(() => parseCase(text), /unknown case/);
	}
});

test("the median sits between the middle two of an even count", () => {
	assert.equal(median([9, 1, 5]), 5);
	assert.equal(median([4, 1, 3, 2]), 2.5);
});

test("ranges are cut to the file and other requests get all of it", () => {
	assert.deepEqual(parseRange("bytes=5-", 10), {
		partial: true,
		start: 5,
		end: 9,
	});
	assert.deepEqual(parseRange("bytes=0-99", 10), {
		partial: true,
		start: 0,
		end: 9,
	});
	assert.deepEqual(parseRange(undefined, 10), {
		partial: false,
		start: 0,
		end: 9,
	});
});

test("small files are 1 KiB and differ from each other", () => {
	assert.equal(smallBody(1).length, 1024);
	assert.notDeepEqual(smallBody(1), smallBody(2));
	assert.deepEqual(smallBody(1), smallBody("1"));
});

test("the tracker lists one compact peer per seed", () => {
	const reply = trackerReply("10.9.0.2", 20000, 2);
	const peers = [10, 9, 0, 2, 0x4e, 0x20, 10, 9, 0, 2, 0x4e, 0x21];
	const head = Buffer.from("d8:intervali1800e5:peers12:");
	assert.deepEqual(
		reply,
		Buffer.concat([head, Buffer.from(peers), Buffer.from("e")]),
	);
});

test("CPU time and peak memory are read from both kinds of time output", () => {
	const mac =
		"        1.20 real         0.25 user         0.25 sys\n            10485760  maximum resident set size\n";
	assert.deepEqual(parseUsage(mac), { cpu: 0.5, rss: 10 });
	const gnu =
		"\tUser time (seconds): 0.25\n\tSystem time (seconds): 0.25\n\tMaximum resident set size (kbytes): 2048\n";
	assert.deepEqual(parseUsage(gnu), { cpu: 0.5, rss: 2 });
});

test("the tracker refuses an announce it cannot answer", () => {
	const bad = [
		["10.9.0", 20000, 2],
		["10.9.0.256", 20000, 2],
		["a.b.c.d", 20000, 2],
		["10.9.0.2", 0, 2],
		["10.9.0.2", 65535, 2],
		["10.9.0.2", 20000, 0],
		["10.9.0.2", 20000, 1.5],
		["10.9.0.2", 20000, 100000],
		["10.9.0.2", Number.NaN, 2],
	];
	for (const [host, port, count] of bad) {
		assert.throws(() => trackerReply(host, port, count), RangeError);
	}
});

test("a request the file server cannot answer does not take it down", async () => {
	const dir = scratch();
	writeFileSync(join(dir, "blob-1"), "0123456789");
	const server = http.createServer((req, res) => serveRequest(dir, req, res));
	await new Promise((done) => server.listen(0, "127.0.0.1", done));
	const origin = `http://127.0.0.1:${server.address().port}`;
	const get = async (path, range) => {
		const headers = range ? { range } : {};
		const reply = await fetch(origin + path, { headers });
		const body = await reply.text();
		return [reply.status, body, reply.headers.get("content-range")];
	};
	try {
		assert.deepEqual(await get("/blob/missing"), [404, "", null]);
		assert.deepEqual(await get("/blob/"), [404, "", null]);
		assert.deepEqual(await get("/a/b/c/announce"), [400, "", null]);
		assert.deepEqual(await get("/10.9.0.2/1/99999/announce"), [400, "", null]);
		const past = await get("/blob/blob-1", "bytes=20-");
		assert.deepEqual(past, [416, "", "bytes */10"]);
		const part = await get("/blob/blob-1", "bytes=2-5");
		assert.deepEqual(part, [206, "2345", "bytes 2-5/10"]);
		assert.deepEqual(await get("/blob/blob-1"), [200, "0123456789", null]);
		assert.equal((await get("/small/3"))[1].length, 1024);
		assert.equal((await get("/10.9.0.2/20000/2/announce"))[0], 200);
	} finally {
		server.close();
		rmSync(dir, { recursive: true, force: true });
	}
});

test("a fixture has exactly the size asked for", () => {
	const dir = scratch();
	try {
		const file = join(dir, "blob-2");
		writeBlob(file, 2);
		assert.equal(statSync(file).size, 2 * 1024 * 1024);
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});

test("RPC calls end when the engine goes away or the deadline passes", async () => {
	const engine = new Engine("", "", {});
	const sent = [];
	engine.socket = { send: (text) => sent.push(JSON.parse(text)) };

	const answered = engine.call("getVersion");
	engine.receive({ id: sent[0].id, result: "1.0" });
	assert.equal(await answered, "1.0");
	engine.receive({ id: 999, result: "late" });

	engine.deadline = performance.now() + 20;
	await assert.rejects(engine.call("addUri", ["x"]), /addUri timed out/);
	await assert.rejects(engine.finished(["gid"]), /timed out/);

	engine.deadline = Number.POSITIVE_INFINITY;
	const pending = engine.call("addUri", ["x"]);
	const waiting = engine.finished(["gid"]);
	engine.drop(new Error("the engine closed its RPC connection"));
	await assert.rejects(pending, /closed its RPC connection/);
	await assert.rejects(waiting, /closed its RPC connection/);
	await assert.rejects(engine.call("tellStatus"), /closed its RPC connection/);
});

test("a finished download is reported with the time it finished", async () => {
	const engine = new Engine("", "", {});
	engine.socket = { send() {} };
	const waiting = engine.finished(["a", "b"]);
	engine.receive({
		method: "aria2.onDownloadComplete",
		params: [{ gid: "a" }],
	});
	engine.receive({
		method: "aria2.onDownloadComplete",
		params: [{ gid: "b" }],
	});
	assert.equal(await waiting, engine.done.get("b").at);
});

function fakeShell({ taken = false, failOn = null } = {}) {
	const ran = [];
	return {
		ran,
		run(text) {
			if (failOn && text.includes(failOn)) {
				throw new Error(`${failOn} failed`);
			}
			ran.push(text);
		},
		ok(text) {
			const probe = /netns list|link show/.test(text);
			if (!probe) {
				ran.push(text);
			}
			return probe ? taken : true;
		},
	};
}

test("a link that is already there is left alone", () => {
	const shell = fakeShell({ taken: true });
	const link = { rtt: 40, loss: 1, mbit: 0 };
	assert.throws(() => shapeLink(link, false, shell), /already there/);
	assert.deepEqual(shell.ran, []);
});

test("a link that fails half way removes what it made", () => {
	const shell = fakeShell({ failOn: "ethtool" });
	const link = { rtt: 40, loss: 1, mbit: 0 };
	assert.throws(() => shapeLink(link, false, shell), /ethtool failed/);
	assert.deepEqual(shell.ran.slice(-2), [
		"ip link del bench0",
		"ip netns del bench",
	]);

	const early = fakeShell({ failOn: "veth" });
	assert.throws(() => shapeLink(link, false, early), /veth failed/);
	assert.deepEqual(early.ran, ["ip netns add bench", "ip netns del bench"]);
});

test("a finished run removes its link once", () => {
	const shell = fakeShell();
	const remove = shapeLink({ rtt: 40, loss: 1, mbit: 10 }, true, shell);
	assert.ok(shell.ran.some((text) => text.includes("delay 20ms loss 1%")));
	assert.ok(shell.ran.some((text) => text.includes("rate 10mbit")));
	assert.ok(shell.ran.some((text) => text.includes("iptables")));
	const before = shell.ran.length;
	remove();
	remove();
	assert.deepEqual(shell.ran.slice(before), [
		"ip link del bench0",
		"ip netns del bench",
	]);
});

test("the default workspace is new, private and removed afterwards", () => {
	const first = openWorkspace();
	const second = openWorkspace();
	try {
		assert.notEqual(first.work, second.work);
		if (process.platform !== "win32") {
			assert.equal(statSync(first.work).mode & 0o077, 0);
		}
	} finally {
		first.remove();
		second.remove();
	}
	assert.equal(existsSync(first.work), false);
});

test("a workspace others can write to is refused", {
	skip: process.platform === "win32",
}, () => {
	const dir = scratch();
	try {
		const open = join(dir, "open");
		const mine = openWorkspace(join(dir, "mine"));
		assert.equal(statSync(mine.work).mode & 0o077, 0);
		mine.remove();
		assert.equal(existsSync(mine.work), true);

		openWorkspace(open);
		chmodSync(open, 0o777);
		assert.throws(() => openWorkspace(open), /only you can write to/);

		symlinkSync(mine.work, join(dir, "link"));
		assert.throws(() => openWorkspace(join(dir, "link")), /only you/);
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});
