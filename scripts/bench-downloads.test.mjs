import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import {
	chmodSync,
	existsSync,
	mkdirSync,
	mkdtempSync,
	realpathSync,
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
	fileHandler,
	isHandshakeFor,
	killTree,
	median,
	openWorkspace,
	parseCase,
	parseRange,
	parseTimeout,
	parseUsage,
	requireCli,
	serveRequest,
	shapeLink,
	smallBody,
	swarmSizes,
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
	bad.push("queue:1.5", "http:0.5", "bt:1:1.5", "http:1e400", "bt:1:101");
	for (const text of bad) {
		assert.throws(() => parseCase(text), /unknown case/);
	}
	assert.equal(parseCase("bt:1:100").seeds, 100);
});

test("a timeout is a number of seconds a timer can hold", () => {
	assert.equal(parseTimeout("300"), 300_000);
	assert.equal(parseTimeout("0.5"), 500);
	for (const text of ["abc", "", "0", "-1", "Infinity", "2147479"]) {
		assert.throws(() => parseTimeout(text), /not a usable number of seconds/);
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
		["10.9..2", 20000, 2],
		["10.9.0.2.", 20000, 2],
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

test("only the server of this run answers its readiness check", async () => {
	const dir = scratch();
	const ours = http.createServer(fileHandler(dir, "this-run"));
	const theirs = http.createServer(fileHandler(dir, "another-run"));
	const untold = http.createServer(fileHandler(dir, undefined));
	const servers = [ours, theirs, untold];
	const status = async (server) => {
		await new Promise((done) => server.listen(0, "127.0.0.1", done));
		const { port } = server.address();
		return (await fetch(`http://127.0.0.1:${port}/ready/this-run`)).status;
	};
	try {
		assert.deepEqual(await Promise.all(servers.map(status)), [204, 404, 404]);
	} finally {
		for (const server of servers) {
			server.close();
		}
		rmSync(dir, { recursive: true, force: true });
	}
});

test("an engine that cannot be started says so and can still be stopped", async () => {
	const dir = scratch();
	const missing = join(dir, "no-such-risuko");
	const engine = new Engine(missing, join(dir, "home"), {
		dir,
		port: 1,
		rpcPort: 1,
	});
	try {
		await assert.rejects(engine.start(), /no-such-risuko could not start/);
		await engine.stop();
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});

test("a forced stop reaches the services under the supervisor", {
	skip: process.platform === "win32",
}, async () => {
	// The service holds the pipe for as long as it runs, and a killed one that nobody reaped has let go of it
	const nested =
		"const { spawn } = require('node:child_process');" +
		"spawn('sleep', ['60'], { stdio: ['ignore', 'inherit', 'ignore'] });" +
		"console.log('up'); setInterval(() => {}, 1000);";
	const outer = spawn(process.execPath, ["-e", nested], {
		stdio: ["ignore", "pipe", "inherit"],
		detached: true,
	});
	const released = new Promise((done) => outer.stdout.once("end", done));
	await new Promise((done) => outer.stdout.once("data", done));
	let late;
	const outlived = new Promise((_, fail) => {
		const error = new Error("the service outlived the stop");
		late = setTimeout(() => fail(error), 10_000);
	});
	try {
		killTree(outer);
		await Promise.race([released, outlived]);
	} finally {
		clearTimeout(late);
		try {
			process.kill(-outer.pid, "SIGKILL");
		} catch {}
	}

	const killed = [];
	const groupless = { pid: undefined, kill: (signal) => killed.push(signal) };
	killTree(groupless, () => {
		throw new Error("no such group");
	});
	assert.deepEqual(killed, ["SIGKILL"]);
});

test("only a seed of the torrent passes for one", () => {
	const hash = "0123456789abcdef0123456789abcdef01234567";
	const reply = (protocol, infoHash) =>
		Buffer.concat([
			Buffer.from([protocol.length]),
			Buffer.from(protocol),
			Buffer.alloc(8),
			Buffer.from(infoHash, "hex"),
			Buffer.alloc(20, 7),
		]);
	const seed = reply("BitTorrent protocol", hash);
	assert.equal(isHandshakeFor(seed, hash), true);
	assert.equal(isHandshakeFor(seed, hash.toUpperCase()), true);
	assert.equal(isHandshakeFor(seed.subarray(0, 47), hash), false);
	const other = reply("BitTorrent protocol", "ff".repeat(20));
	assert.equal(isHandshakeFor(other, hash), false);
	const web = Buffer.from(`HTTP/1.1 400 Bad Request\r\n${"x".repeat(60)}`);
	assert.equal(isHandshakeFor(web, hash), false);
});

test("a run takes no more torrent sizes than its seed ports hold", () => {
	const cases = (count) =>
		Array.from({ length: count }, (_, i) => parseCase(`bt:${i + 1}:2`));
	assert.equal(swarmSizes(cases(10)).length, 10);
	const repeated = [...cases(10), parseCase("bt:3:5"), parseCase("http:99")];
	assert.deepEqual(swarmSizes(repeated), swarmSizes(cases(10)));
	assert.throws(() => swarmSizes(cases(11)), /only 10 fit/);
});

test("a binary without the torrent command is refused before it is run", () => {
	const asked = [];
	const answering = (help) => (bin, args, options) => {
		asked.push([bin, args, options.timeout > 0]);
		return Buffer.from(help);
	};
	const cli = "Commands:\n  serve           Start\n  create-torrent  Create\n";
	const desktop = "Commands:\n  download  Download\n  serve     Start\n";
	requireCli("risuko", answering(cli));
	assert.deepEqual(asked, [["risuko", ["--help"], true]]);
	assert.throws(
		() => requireCli("risuko", answering(desktop)),
		/cannot make torrents/,
	);
	const mentioned = "Commands:\n  serve  Not the create-torrent command\n";
	assert.throws(
		() => requireCli("risuko", answering(mentioned)),
		/cannot make torrents/,
	);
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

function fakeShell({ taken = [], failOn = null } = {}) {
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
			return probe ? taken.some((what) => text.includes(what)) : true;
		},
	};
}

test("a namespace or an interface that is already there is left alone", () => {
	const link = { rtt: 40, loss: 1, mbit: 0 };
	for (const found of ["netns list", "link show"]) {
		const shell = fakeShell({ taken: [found] });
		assert.throws(() => shapeLink(link, false, shell), /already there/);
		assert.deepEqual(shell.ran, []);
	}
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

test("a workspace under a folder others can change is refused", {
	skip: process.platform === "win32",
}, () => {
	const dir = scratch();
	try {
		const shared = join(dir, "shared");
		mkdirSync(shared);
		chmodSync(shared, 0o777);
		const under = join(shared, "work");
		assert.throws(() => openWorkspace(under), /which others can change/);
		chmodSync(shared, 0o1777);
		assert.equal(openWorkspace(under).work, realpathSync(under));

		mkdirSync(join(dir, "kept"));
		symlinkSync(join(dir, "kept"), join(dir, "alias"));
		const through = openWorkspace(join(dir, "alias", "work"));
		assert.equal(through.work, join(realpathSync(dir), "kept", "work"));
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});
