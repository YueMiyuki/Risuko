#!/usr/bin/env node
import { execFileSync, spawn, spawnSync } from "node:child_process";
import cluster from "node:cluster";
import { createHash, randomBytes } from "node:crypto";
import {
	closeSync,
	cpSync,
	createReadStream,
	existsSync,
	lstatSync,
	mkdirSync,
	mkdtempSync,
	openSync,
	readFileSync,
	realpathSync,
	rmSync,
	statSync,
	writeFileSync,
	writeSync,
} from "node:fs";
import http from "node:http";
import https from "node:https";
import { connect, isIPv4 } from "node:net";
import { tmpdir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";

const SELF = fileURLToPath(import.meta.url);
const SECRET = "bench";
const MIB = 1024 * 1024;
const TORRENT_ARGS = ["--format", "v1", "--piece-size", "1M", "--no-date"];
const HTTP_PORT = 18931;
const HTTPS_PORT = 18932;
const SEED_PORT = 20000;
const LEECH_PORT = 21000;
const SOURCE_PORT = 19999;
const SLOTS_PER_SIZE = 100;
const SEED_SLOTS = 1000;
const STARTUP_GRACE_MS = 5000;
const LONGEST_TIMER_MS = 2 ** 31 - 1;
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

export function smallBody(index) {
	const digest = createHash("sha512").update(String(index)).digest();
	return Buffer.concat(Array(16).fill(digest));
}

export function median(values) {
	const sorted = [...values].sort((a, b) => a - b);
	const mid = sorted.length >> 1;
	return sorted.length % 2 ? sorted[mid] : (sorted[mid - 1] + sorted[mid]) / 2;
}

export function parseCase(text) {
	const [kind, size = "1024", seeds = "1"] = text.split(":");
	const warm = text === "cli:warm";
	const spec = {
		name: text,
		kind,
		size: warm ? 1 : Number(size),
		seeds: Number(seeds),
		warm,
	};
	const known = ["http", "https", "queue", "cli", "bt"].includes(kind);
	const counted = [spec.size, spec.seeds].every(
		(count) => Number.isSafeInteger(count) && count > 0,
	);
	// Each size keeps its seeds in a range of slots of its own
	if (!known || !counted || spec.seeds > SLOTS_PER_SIZE) {
		throw new Error(`unknown case ${text}`);
	}
	return spec;
}

// A timer given anything else fires after a millisecond
export function parseTimeout(text) {
	const ms = Number(text) * 1000;
	const fits =
		Number.isFinite(ms) && ms > 0 && ms + STARTUP_GRACE_MS <= LONGEST_TIMER_MS;
	if (!fits) {
		throw new Error(`--timeout ${text} is not a usable number of seconds`);
	}
	return ms;
}

export function parseUsage(text) {
	const mac =
		/([\d.]+) user\s+([\d.]+) sys[\s\S]*?(\d+)\s+maximum resident set size/.exec(
			text,
		);
	if (mac) {
		return { cpu: Number(mac[1]) + Number(mac[2]), rss: Number(mac[3]) / MIB };
	}
	const field = (name) =>
		Number(new RegExp(`${name}.*: ([\\d.]+)`).exec(text)?.[1]);
	const cpu = field("User time") + field("System time");
	return { cpu, rss: field("Maximum resident set size") / 1024 };
}

export function parseRange(header, total) {
	const match = /^bytes=(\d+)-(\d*)$/.exec(header ?? "");
	if (!match) {
		return { partial: false, start: 0, end: total - 1 };
	}
	const end = match[2] ? Math.min(Number(match[2]), total - 1) : total - 1;
	return { partial: true, start: Number(match[1]), end };
}

export function trackerReply(host, firstPort, count) {
	const address = isIPv4(String(host));
	const octets = String(host).split(".").map(Number);
	const ports =
		Number.isInteger(firstPort) &&
		Number.isInteger(count) &&
		firstPort > 0 &&
		count > 0 &&
		count <= 1000 &&
		firstPort + count <= 65536;
	if (!address || !ports) {
		throw new RangeError("not an announce this tracker can answer");
	}
	const peers = Buffer.alloc(count * 6);
	for (let i = 0; i < count; i++) {
		peers.set(octets, i * 6);
		peers.writeUInt16BE(firstPort + i, i * 6 + 4);
	}
	const head = Buffer.from(`d8:intervali1800e5:peers${peers.length}:`);
	return Buffer.concat([head, peers, Buffer.from("e")]);
}

function answer(dataDir, req, res) {
	const path = new URL(req.url, "http://localhost").pathname.split("/");
	if (path[4] === "announce") {
		const body = trackerReply(path[1], Number(path[2]), Number(path[3]));
		res.writeHead(200, { "content-length": body.length });
		res.end(body);
		return;
	}
	const small = path[1] === "small" ? smallBody(path[2]) : null;
	const file = join(dataDir, basename(path[2] ?? ""));
	const found = small ? null : statSync(file, { throwIfNoEntry: false });
	if (!small && !found?.isFile()) {
		res.writeHead(404).end();
		return;
	}
	const total = small ? small.length : found.size;
	const { partial, start, end } = parseRange(req.headers.range, total);
	if (start > end) {
		const none = partial
			? { "content-range": `bytes */${total}` }
			: { "content-length": 0 };
		res.writeHead(partial ? 416 : 200, none).end();
		return;
	}
	const headers = {
		"accept-ranges": "bytes",
		"content-length": end - start + 1,
		etag: '"bench"',
	};
	if (partial) {
		headers["content-range"] = `bytes ${start}-${end}/${total}`;
	}
	res.writeHead(partial ? 206 : 200, headers);
	if (small) {
		res.end(small.subarray(start, end + 1));
	} else {
		const stream = createReadStream(file, { start, end, highWaterMark: MIB });
		stream.on("error", () => res.destroy());
		res.on("close", () => stream.destroy());
		stream.pipe(res);
	}
}

export function serveRequest(dataDir, req, res) {
	try {
		answer(dataDir, req, res);
	} catch {
		if (res.headersSent) {
			res.destroy();
		} else {
			res.writeHead(400).end();
		}
	}
}

// Only the server this run started knows the token, so one left by another run is not taken for it
export function fileHandler(dataDir, token) {
	return (req, res) => {
		if (token && req.url === `/ready/${token}`) {
			res.writeHead(204).end();
		} else {
			serveRequest(dataDir, req, res);
		}
	};
}

function runFileServer(dataDir, tlsDir, token) {
	if (cluster.isPrimary) {
		for (let i = 0; i < 8; i++) {
			cluster.fork();
		}
		// A worker that cannot have the port ends the server instead of leaving it half up
		cluster.on("exit", () => process.exit(1));
		return;
	}
	const handler = fileHandler(dataDir, token);
	const options = { keepAliveTimeout: 60_000, noDelay: true };
	http.createServer(options, handler).listen(HTTP_PORT, "0.0.0.0", 1024);
	const tls = {
		key: readFileSync(join(tlsDir, "leaf.key")),
		cert: readFileSync(join(tlsDir, "leaf.pem")),
	};
	https
		.createServer({ ...options, ...tls }, handler)
		.listen(HTTPS_PORT, "0.0.0.0", 1024);
}

function cpuSeconds(pid) {
	if (process.platform === "linux") {
		const stat = readFileSync(`/proc/${pid}/stat`, "utf8");
		const fields = stat.slice(stat.lastIndexOf(")") + 2).split(" ");
		return (Number(fields[11]) + Number(fields[12])) / 100;
	}
	const text = execFileSync("ps", ["-o", "cputime=", "-p", String(pid)], {
		encoding: "utf8",
	});
	return text
		.trim()
		.split(":")
		.reduce((sum, part) => sum * 60 + Number(part), 0);
}

function rssMiB(pid) {
	if (process.platform === "linux") {
		const status = readFileSync(`/proc/${pid}/status`, "utf8");
		return Number(/VmHWM:\s+(\d+)/.exec(status)[1]) / 1024;
	}
	const out = spawnSync("ps", ["-o", "rss=", "-p", String(pid)], {
		encoding: "utf8",
	});
	return Number(out.stdout.trim()) / 1024;
}

// Only Linux keeps the peak, so polled readings elsewhere go in a column of their own
const RSS_KEY = process.platform === "linux" ? "rss" : "rssSampled";

function accepts(port) {
	return new Promise((done) => {
		const socket = connect(port, "127.0.0.1");
		socket.on("connect", () => done(true)).on("error", () => done(false));
		socket.on("connect", () => socket.destroy());
	});
}

const HANDSHAKE_START = Buffer.concat([
	Buffer.from([19]),
	Buffer.from("BitTorrent protocol"),
]);

// Any server answers something, and only a seed of this torrent answers with its hash
export function isHandshakeFor(reply, infoHash) {
	const hash = reply.subarray(28, 48).toString("hex");
	return (
		reply.subarray(0, 20).equals(HANDSHAKE_START) &&
		hash.length === 40 &&
		hash === String(infoHash).toLowerCase()
	);
}

function answersHandshake(port, infoHash) {
	return new Promise((done) => {
		const socket = connect(port, "127.0.0.1");
		const hello = [HANDSHAKE_START, Buffer.alloc(8)];
		hello.push(Buffer.from(infoHash, "hex"), randomBytes(20));
		let reply = Buffer.alloc(0);
		socket.on("connect", () => socket.write(Buffer.concat(hello)));
		socket.on("data", (part) => {
			reply = Buffer.concat([reply, part]);
			if (reply.length >= 48) {
				socket.destroy(done(isHandshakeFor(reply, infoHash)));
			}
		});
		socket.on("error", () => done(false)).on("close", () => done(false));
	});
}

export class Engine {
	constructor(bin, home, options) {
		Object.assign(this, {
			bin,
			home,
			options,
			waiting: new Map(),
			done: new Map(),
			id: 0,
			deadline: Number.POSITIVE_INFINITY,
			closed: null,
		});
	}

	async start() {
		const config =
			process.platform === "darwin"
				? join(this.home, "Library/Application Support/app.risuko.Risuko")
				: join(this.home, ".config/app.risuko.Risuko");
		mkdirSync(config, { recursive: true });
		const { rpcPort, dir, port, system = {}, user = {} } = this.options;
		const defaults = {
			dir,
			"rpc-listen-port": rpcPort,
			"rpc-secret": SECRET,
			"rpc-secret-initialized": true,
			"listen-port": port,
			"dht-listen-port": port + 2000,
			"bt-enable-upnp": false,
			"bt-enable-lsd": false,
			"ed2k-enable-kad": false,
			"ed2k-enable-upload": false,
			"ed2k-server": "",
		};
		writeFileSync(
			join(config, "system.json"),
			JSON.stringify({ ...defaults, ...system }),
		);
		writeFileSync(join(config, "user.json"), JSON.stringify(user));
		const env = { ...process.env, HOME: this.home, ...this.options.env };
		delete env.XDG_CONFIG_HOME;
		const log = openSync(join(this.home, "engine.log"), "a");
		this.child = spawn(this.bin, ["serve", "--rpc-port", String(rpcPort)], {
			env,
			stdio: ["ignore", log, log],
		});
		closeSync(log);
		let unstarted = null;
		this.exited = new Promise((done) => {
			this.child.on("exit", done);
			// A binary that is not there ends with this and never exits
			this.child.on("error", (error) => {
				unstarted = new Error(`${this.bin} could not start: ${error.message}`);
				done();
			});
		});
		for (let attempt = 0; ; attempt++) {
			try {
				this.socket = await this.connect(rpcPort);
				return this;
			} catch (error) {
				if (unstarted) {
					throw unstarted;
				}
				if (attempt > 600 || this.child.exitCode !== null) {
					throw error;
				}
				await sleep(50);
			}
		}
	}

	connect(rpcPort) {
		return new Promise((done, fail) => {
			const socket = new WebSocket(`ws://127.0.0.1:${rpcPort}/jsonrpc`);
			const lost = (why) => {
				fail(new Error("RPC is not up"));
				if (this.socket === socket) {
					this.drop(new Error(why));
				}
			};
			socket.onopen = () => done(socket);
			socket.onerror = () => lost("the engine's RPC connection failed");
			socket.onclose = () => lost("the engine closed its RPC connection");
			socket.onmessage = ({ data }) => this.receive(JSON.parse(data));
		});
	}

	drop(error) {
		this.closed ??= error;
		for (const { reject, timer } of this.waiting.values()) {
			clearTimeout(timer);
			reject(this.closed);
		}
		this.waiting.clear();
		this.onDone?.();
	}

	receive(message) {
		if (message.method) {
			const gid = message.params?.[0]?.gid;
			const event = message.method.replace(/^.*\.on/, "");
			if (/Complete|Error/.test(event) && !this.done.has(gid)) {
				this.done.set(gid, { event, at: performance.now() });
				this.onDone?.();
			}
			return;
		}
		const asked = this.waiting.get(message.id);
		if (!asked) {
			return;
		}
		this.waiting.delete(message.id);
		clearTimeout(asked.timer);
		if (message.error) {
			asked.reject(new Error(JSON.stringify(message.error)));
		} else {
			asked.resolve(message.result);
		}
	}

	call(method, ...params) {
		const id = ++this.id;
		return new Promise((done, fail) => {
			if (this.closed) {
				fail(this.closed);
				return;
			}
			const left = this.deadline - performance.now();
			const timer = Number.isFinite(left)
				? setTimeout(
						() => {
							this.waiting.delete(id);
							fail(new Error(`${method} timed out`));
						},
						Math.max(0, left),
					)
				: undefined;
			this.waiting.set(id, { resolve: done, reject: fail, timer });
			const body = {
				jsonrpc: "2.0",
				id,
				method: `aria2.${method}`,
				params: [`token:${SECRET}`, ...params],
			};
			this.socket.send(JSON.stringify(body));
		});
	}

	async finished(gids) {
		while (!gids.every((gid) => this.done.has(gid))) {
			if (this.closed) {
				throw this.closed;
			}
			const left = this.deadline - performance.now();
			if (left <= 0) {
				throw new Error("timed out");
			}
			await new Promise((done) => {
				const timer = setTimeout(done, Math.min(left, 2 ** 31 - 1));
				this.onDone = () => {
					clearTimeout(timer);
					done();
				};
			});
		}
		for (const gid of gids) {
			if (this.done.get(gid).event === "DownloadError") {
				this.deadline = Math.max(this.deadline, performance.now() + 5000);
				throw new Error(
					JSON.stringify(await this.call("tellStatus", gid, ["errorMessage"])),
				);
			}
		}
		return Math.max(...gids.map((gid) => this.done.get(gid).at));
	}

	async stop(signal = "SIGTERM") {
		this.socket?.close();
		this.child.kill(signal);
		const timer = setTimeout(() => this.child.kill("SIGKILL"), 8000);
		await this.exited;
		clearTimeout(timer);
	}
}

async function until(what, deadline, ready, every = 50) {
	while (!(await ready())) {
		if (performance.now() > deadline) {
			throw new Error(`${what} did not become ready in time`);
		}
		await sleep(every);
	}
}

function watched(what, child) {
	let failure = null;
	child.on("error", (error) => {
		failure = new Error(`${what} could not start: ${error.message}`);
	});
	child.on("exit", (code) => {
		failure ??= new Error(`${what} exited with ${code}`);
	});
	return () => {
		if (failure) {
			throw failure;
		}
	};
}

async function runServers(spec) {
	// The run these are for is gone once its end of the pipe closes, and that can be before they are up
	const released = new Promise((done) => process.stdin.once("end", done));
	process.stdin.resume();
	const unwanted = released.then(() => {
		throw new Error("the run ended before its servers were up");
	});
	const stop = await Promise.race([startServers(spec), unwanted]);
	process.stdout.write("READY\n");
	await released;
	await stop();
}

async function startServers({ bin, work, sizes, seeds, startupMs }) {
	const deadline = performance.now() + startupMs;
	const token = randomBytes(16).toString("hex");
	const server = spawn(
		process.execPath,
		[SELF, "--role", "files", "--work", work, "--token", token],
		{
			stdio: ["ignore", "inherit", "inherit"],
		},
	);
	const serverRuns = watched("the file server", server);
	const seeding = (engine, name) =>
		until(
			name,
			deadline,
			async () => {
				const [task] = await engine.call("tellActive", ["seeder", "infoHash"]);
				return (
					task?.seeder === "true" &&
					(await answersHandshake(engine.options.port, task.infoHash))
				);
			},
			100,
		);
	const seeder = (slot, home) => {
		const engine = new Engine(bin, home, {
			dir: join(work, "seeded"),
			port: SEED_PORT + slot,
			rpcPort: 23000 + slot,
			system: { "seed-ratio": 0, "seed-time": 0 },
			user: { "enable-seeding": true, "keep-seeding": true },
		});
		engine.deadline = deadline;
		return engine;
	};
	await until("the file server", deadline, async () => {
		serverRuns();
		const ready = `http://127.0.0.1:${HTTP_PORT}/ready/${token}`;
		const probe = await fetch(ready).catch(() => null);
		return probe?.status === 204;
	});
	rmSync(join(work, "seeded"), { recursive: true, force: true });
	const engines = [];
	for (const [group, size] of sizes.entries()) {
		const template = join(work, "template");
		rmSync(template, { recursive: true, force: true });
		const first = await seeder(group * SLOTS_PER_SIZE, template).start();
		const torrent = join(work, `seed-${size}.torrent`);
		const source = [
			"--no-conf",
			"-q",
			"-d",
			join(work, "data"),
			"--check-integrity=true",
			"--seed-ratio=0",
		];
		source.push("--enable-dht=false", `--listen-port=${SOURCE_PORT}`, torrent);
		const aria = spawn("aria2c", source, { stdio: "ignore" });
		const ariaRuns = watched("the aria2c source", aria);
		await until(
			"the aria2c source",
			deadline,
			() => {
				ariaRuns();
				return accepts(SOURCE_PORT);
			},
			100,
		);
		await first.call("addTorrent", readFileSync(torrent, "base64"), []);
		await seeding(first, `the first seeder of blob-${size}`);
		await first.stop();
		aria.kill("SIGKILL");
		for (let i = 0; i < seeds; i++) {
			const slot = group * SLOTS_PER_SIZE + i;
			const home = join(work, `seed-${slot}`);
			rmSync(home, { recursive: true, force: true });
			cpSync(template, home, { recursive: true });
			engines.push(seeder(slot, home));
		}
	}
	for (let i = 0; i < engines.length; i += 8) {
		await Promise.all(
			engines.slice(i, i + 8).map(async (engine) => {
				await engine.start();
				await engine.call("unpauseAll");
				await seeding(engine, `the seeder on port ${engine.options.port}`);
			}),
		);
	}
	return async () => {
		await Promise.all(engines.map((engine) => engine.stop("SIGKILL")));
		server.kill();
	};
}

export function writeBlob(file, size) {
	const fd = openSync(file, "w");
	try {
		for (let i = 0; i < size; i++) {
			const block = randomBytes(MIB);
			for (let at = 0; at < MIB; ) {
				const wrote = writeSync(fd, block, at);
				if (!(wrote > 0)) {
					throw new Error(`${file} stopped taking data`);
				}
				at += wrote;
			}
		}
	} finally {
		closeSync(fd);
	}
	if (statSync(file).size !== size * MIB) {
		throw new Error(`${file} is not ${size} MiB`);
	}
}

// The desktop app is built under the same file name, and it opens its window for a command it does not have
export function requireCli(bin, run = execFileSync) {
	const help = String(
		run(bin, ["--help"], {
			timeout: 10_000,
			stdio: ["ignore", "pipe", "ignore"],
		}),
	);
	if (!/^\s+create-torrent\s/m.test(help)) {
		throw new Error(
			`${bin} cannot make torrents: build the CLI with cargo build -p risuko-cli`,
		);
	}
}

// Seeds listen on SEED_SLOTS ports, and the ones above those belong to the leech and to RPC
export function swarmSizes(specs) {
	const swarm = specs.filter((spec) => spec.kind === "bt");
	const sizes = [...new Set(swarm.map((spec) => spec.size))];
	const most = SEED_SLOTS / SLOTS_PER_SIZE;
	if (sizes.length > most) {
		throw new Error(
			`${sizes.length} torrent sizes in one run, and only ${most} fit`,
		);
	}
	return sizes;
}

function makeData(bin, work, sizes, swarm, host) {
	const data = join(work, "data");
	mkdirSync(data, { recursive: true });
	for (const size of sizes) {
		const file = join(data, `blob-${size}`);
		if (existsSync(file) && statSync(file).size === size * MIB) {
			continue;
		}
		writeBlob(file, size);
	}
	const seeded = swarmSizes(swarm);
	if (seeded.length > 0) {
		requireCli(bin);
	}
	const torrent = (size, out, ...extra) =>
		execFileSync(
			bin,
			[
				"create-torrent",
				join(data, `blob-${size}`),
				"-o",
				join(work, out),
				"-f",
				...extra,
				...TORRENT_ARGS,
			],
			{ stdio: "ignore" },
		);
	for (const size of seeded) {
		torrent(
			size,
			`seed-${size}.torrent`,
			"-a",
			"http://127.0.0.1:" +
				HTTP_PORT +
				"/127.0.0.1/" +
				SOURCE_PORT +
				"/1/announce",
		);
	}
	for (const { size, seeds } of swarm) {
		const first = SEED_PORT + seeded.indexOf(size) * SLOTS_PER_SIZE;
		const tracker =
			"http://" +
			host +
			":" +
			HTTP_PORT +
			"/" +
			host +
			"/" +
			first +
			"/" +
			seeds +
			"/announce";
		torrent(size, `leech-${size}-${seeds}.torrent`, "-a", tracker);
	}
	return seeded;
}

function makeCertificates(work, host) {
	const dir = join(work, "tls");
	mkdirSync(dir, { recursive: true });
	const openssl = (...args) =>
		execFileSync("openssl", args, { cwd: dir, stdio: "ignore" });
	const key = [
		"-newkey",
		"ec",
		"-pkeyopt",
		"ec_paramgen_curve:P-256",
		"-nodes",
	];
	openssl(
		"req",
		"-x509",
		...key,
		"-keyout",
		"ca.key",
		"-out",
		"ca.pem",
		"-days",
		"30",
		"-subj",
		"/CN=bench ca",
		"-addext",
		"basicConstraints=critical,CA:TRUE",
	);
	openssl(
		"req",
		...key,
		"-keyout",
		"leaf.key",
		"-out",
		"leaf.csr",
		"-subj",
		"/CN=bench",
	);
	writeFileSync(
		join(dir, "ext"),
		"subjectAltName=IP:" +
			host +
			"\nbasicConstraints=CA:FALSE\nextendedKeyUsage=serverAuth\n",
	);
	openssl(
		"x509",
		"-req",
		"-in",
		"leaf.csr",
		"-CA",
		"ca.pem",
		"-CAkey",
		"ca.key",
		"-CAcreateserial",
		"-out",
		"leaf.pem",
		"-days",
		"30",
		"-extfile",
		"ext",
	);
	return dir;
}

async function sha256(file) {
	const hash = createHash("sha256");
	for await (const chunk of createReadStream(file, { highWaterMark: MIB })) {
		hash.update(chunk);
	}
	return hash.digest("hex");
}

const TIME = ["/usr/bin/time", process.platform === "darwin" ? "-l" : "-v"];

function runTool(timeout, command, args, env = {}) {
	return new Promise((done, fail) => {
		const started = performance.now();
		const child = spawn(TIME[0], [TIME[1], command, ...args], {
			stdio: ["ignore", "ignore", "pipe"],
			env: { ...process.env, ...env },
			detached: true,
		});
		const timer = setTimeout(
			() => process.kill(-child.pid, "SIGKILL"),
			timeout,
		);
		let text = "";
		child.stderr.on("data", (chunk) => {
			text = (text + chunk).slice(-8192);
		});
		child.on("error", fail);
		child.on("close", (code) => {
			clearTimeout(timer);
			if (code === 0) {
				done({
					secs: (performance.now() - started) / 1000,
					...parseUsage(text),
				});
			} else {
				fail(
					new Error(
						command + (code === null ? " timed out" : ` exited with ${code}`),
					),
				);
			}
		});
	});
}

async function measureEngine(bench, _spec, add) {
	const engine = await new Engine(bench.bin, join(bench.work, "home"), {
		dir: bench.out,
		port: LEECH_PORT,
		rpcPort: 22999,
		env: { SSL_CERT_FILE: join(bench.work, "tls/ca.pem") },
	}).start();
	let peak = 0;
	const sampler =
		process.platform === "linux"
			? null
			: setInterval(() => {
					peak = Math.max(peak, rssMiB(engine.child.pid));
				}, 250);
	try {
		await sleep(300);
		const cpu = cpuSeconds(engine.child.pid);
		const started = performance.now();
		engine.deadline = started + bench.timeoutMs;
		const gids = await add(engine);
		const at = await engine.finished(gids);
		return {
			secs: (at - started) / 1000,
			cpu: cpuSeconds(engine.child.pid) - cpu,
			[RSS_KEY]: Math.max(peak, rssMiB(engine.child.pid)),
		};
	} finally {
		clearInterval(sampler);
		await engine.stop();
	}
}

async function runCase(bench, tool, spec) {
	const blob = `blob-${spec.size}`;
	const scheme = spec.kind === "https" ? "https" : "http";
	const port = spec.kind === "https" ? HTTPS_PORT : HTTP_PORT;
	const origin = `${scheme}://${bench.host}:${port}`;
	const url = `${origin}/blob/${blob}`;
	const target = join(bench.out, blob);
	const ca = join(bench.work, "tls/ca.pem");
	const leech = join(bench.work, `leech-${spec.size}-${spec.seeds}.torrent`);
	const aria = [
		"--no-conf",
		"-q",
		"-d",
		bench.out,
		"--file-allocation=none",
		"--check-certificate=false",
	];
	if (spec.kind === "queue") {
		const urls = Array.from(
			{ length: spec.size },
			(_, i) => `${origin}/small/${i}`,
		);
		if (tool === "risuko") {
			return measureEngine(bench, spec, (engine) =>
				Promise.all(
					urls.map((link, i) =>
						engine.call("addUri", [link], { dir: bench.out, out: String(i) }),
					),
				),
			);
		}
		if (tool === "aria2c") {
			const list = join(bench.work, "urls.txt");
			writeFileSync(
				list,
				urls.map((link, i) => `${link}\n out=${i}`).join("\n"),
			);
			return runTool(bench.timeoutMs, "aria2c", [...aria, "-j5", "-i", list]);
		}
		return null;
	}
	if (spec.kind === "cli") {
		const link = `${origin}/small/0`;
		const out = ["-d", bench.out, "-o", "0"];
		if (tool === "risuko") {
			const home = join(bench.work, "cli-home");
			const env = { HOME: home, XDG_CONFIG_HOME: join(home, ".config") };
			const args = ["download", "--rpc-port", "22998", ...out, link];
			const overwritten = join(bench.out, "0");
			if (spec.warm) {
				await runTool(bench.timeoutMs, bench.bin, args, env);
			}
			rmSync(overwritten, { force: true });
			return runTool(bench.timeoutMs, bench.bin, args, env);
		}
		if (tool === "curl") {
			return runTool(bench.timeoutMs, "curl", [
				"-s",
				"-o",
				join(bench.out, "0"),
				link,
			]);
		}
		return runTool(bench.timeoutMs, "aria2c", [
			...aria,
			"--allow-overwrite=true",
			"-o",
			"0",
			link,
		]);
	}
	if (spec.kind === "bt") {
		if (tool === "risuko") {
			return measureEngine(bench, spec, async (engine) => [
				await engine.call("addTorrent", readFileSync(leech, "base64"), [], {
					dir: bench.out,
				}),
			]);
		}
		if (tool === "aria2c") {
			return runTool(bench.timeoutMs, "aria2c", [
				...aria,
				"--seed-time=0",
				`--listen-port=${LEECH_PORT + 1}`,
				"--enable-dht=false",
				"--enable-peer-exchange=false",
				leech,
			]);
		}
		return null;
	}
	if (tool === "risuko") {
		return measureEngine(bench, spec, async (engine) => [
			await engine.call("addUri", [url], { dir: bench.out, out: blob }),
		]);
	}
	if (tool === "curl") {
		return runTool(bench.timeoutMs, "curl", [
			"-s",
			"--cacert",
			ca,
			"-o",
			target,
			url,
		]);
	}
	return runTool(bench.timeoutMs, "aria2c", [
		...aria,
		"-x16",
		"-s16",
		"-k1M",
		"-o",
		blob,
		url,
	]);
}

async function verify(bench, spec) {
	if (spec.kind === "queue" || spec.kind === "cli") {
		const count = spec.kind === "cli" ? 1 : spec.size;
		for (let i = 0; i < count; i++) {
			if (!readFileSync(join(bench.out, String(i))).equals(smallBody(i))) {
				return false;
			}
		}
		return true;
	}
	const blob = `blob-${spec.size}`;
	bench.hashes[blob] ??= await sha256(join(bench.work, "data", blob));
	return (await sha256(join(bench.out, blob))) === bench.hashes[blob];
}

const SHELL = {
	run: (text) =>
		execFileSync("sh", ["-ec", text], {
			stdio: ["ignore", "ignore", "inherit"],
		}),
	ok: (text) => spawnSync("sh", ["-c", text], { stdio: "ignore" }).status === 0,
};

// Hands back what removes the link. Only what this run made is ever removed
export function shapeLink({ rtt, loss, mbit }, blockTcp, shell = SHELL) {
	const taken =
		shell.ok("ip netns list | awk '{print $1}' | grep -qx bench") ||
		shell.ok("ip link show bench0");
	if (taken) {
		throw new Error(
			"the bench namespace or the bench0 link is already there, and this run did not make it",
		);
	}
	const made = [];
	const remove = () => {
		for (const text of made.splice(0).reverse()) {
			shell.ok(text);
		}
	};
	const half = rtt / 2;
	const rate = mbit ? ` rate ${mbit}mbit` : "";
	try {
		shell.run("ip netns add bench");
		made.push("ip netns del bench");
		shell.run("ip link add bench0 type veth peer name bench1 netns bench");
		made.push("ip link del bench0");
		shell.run("ip addr add 10.9.0.1/24 dev bench0; ip link set bench0 up");
		shell.run(
			"ip -n bench addr add 10.9.0.2/24 dev bench1; ip -n bench link set bench1 up; ip -n bench link set lo up",
		);
		shell.run(
			"ethtool -K bench0 tso off gso off gro off; ip netns exec bench ethtool -K bench1 tso off gso off gro off",
		);
		shell.run(
			"ip netns exec bench tc qdisc add dev bench1 root netem delay " +
				half +
				"ms loss " +
				loss +
				"%" +
				rate +
				" limit 200000",
		);
		shell.run(
			`tc qdisc add dev bench0 root netem delay ${half}ms limit 200000`,
		);
		if (blockTcp) {
			shell.run(
				"ip netns exec bench iptables -A INPUT -i bench1 -p tcp --dport " +
					SEED_PORT +
					":" +
					(SEED_PORT + SEED_SLOTS - 1) +
					" -j REJECT --reject-with tcp-reset",
			);
		}
	} catch (error) {
		remove();
		throw error;
	}
	return remove;
}

function parents(path) {
	const above = [];
	for (let dir = dirname(path); !above.includes(dir); dir = dirname(dir)) {
		above.push(dir);
	}
	return above;
}

// Whoever can rename a folder above the workspace can send every later write somewhere else
function replaceable(dir, uid) {
	const found = lstatSync(dir);
	const loose = (found.mode & 0o022) !== 0 && (found.mode & 0o1000) === 0;
	return (
		(found.uid !== 0 && found.uid !== uid) || (found.isDirectory() && loose)
	);
}

// The services are the supervisor's children, and a kill that reaches it alone leaves them their ports
export function killTree(child, kill = process.kill.bind(process)) {
	try {
		kill(-child.pid, "SIGKILL");
	} catch {
		child.kill("SIGKILL");
	}
}

// A shared temp folder is not a safe place for a fixed name, least of all when run as root
export function openWorkspace(given) {
	if (!given) {
		const work = mkdtempSync(join(tmpdir(), "risuko-bench-"));
		return {
			work,
			remove: () => rmSync(work, { recursive: true, force: true }),
		};
	}
	const work = resolve(given);
	mkdirSync(work, { recursive: true, mode: 0o700 });
	const found = lstatSync(work);
	const mine =
		!process.getuid ||
		(found.uid === process.getuid() && (found.mode & 0o022) === 0);
	if (!found.isDirectory() || !mine) {
		throw new Error(`${work} has to be a folder only you can write to`);
	}
	const real = realpathSync(work);
	if (process.getuid) {
		const above = [...new Set([...parents(work), ...parents(real)])];
		const loose = above.find((dir) => replaceable(dir, process.getuid()));
		if (loose) {
			throw new Error(`${work} sits under ${loose}, which others can change`);
		}
	}
	return { work: real, remove: () => {} };
}

async function main() {
	const { values } = parseArgs({
		options: {
			bin: { type: "string" },
			"seed-bin": { type: "string" },
			case: {
				type: "string",
				multiple: true,
				default: ["cli", "queue:1000", "http:1024", "bt:1024:1"],
			},
			tool: { type: "string", multiple: true, default: ["risuko"] },
			runs: { type: "string", default: "5" },
			timeout: { type: "string", default: "300" },
			work: { type: "string" },
			label: { type: "string", default: "" },
			json: { type: "string" },
			link: { type: "string" },
			utp: { type: "boolean", default: false },
			role: { type: "string" },
			spec: { type: "string" },
			token: { type: "string" },
		},
	});
	if (values.role === "files") {
		const work = resolve(values.work);
		return runFileServer(join(work, "data"), join(work, "tls"), values.token);
	}
	if (values.role === "servers") {
		return runServers(JSON.parse(values.spec)).catch((error) => {
			console.error(error);
			spawnSync("pkill", ["-9", "-P", String(process.pid)]);
			process.exit(1);
		});
	}
	if (!values.bin) {
		throw new Error("pass --bin <path to a risuko CLI build>");
	}

	const specs = values.case.map(parseCase);
	const blobs = specs.filter((spec) =>
		["http", "https", "bt"].includes(spec.kind),
	);
	const sizes = [...new Set(blobs.map((spec) => spec.size))];
	const swarm = specs.filter((spec) => spec.kind === "bt");
	swarmSizes(swarm);
	const host = values.link ? "10.9.0.2" : "127.0.0.1";
	const timeoutMs = parseTimeout(values.timeout);
	const { work, remove: removeWork } = openWorkspace(values.work);
	const rows = [];
	let removeLink = () => {};
	let stopServers = async () => {};
	try {
		const seedBin = resolve(values["seed-bin"] ?? values.bin);
		const seeded = makeData(seedBin, work, sizes, swarm, host);
		makeCertificates(work, host);
		if (values.link) {
			const [rtt, loss = 0, mbit = 0] = values.link.split(",").map(Number);
			removeLink = shapeLink({ rtt, loss, mbit }, values.utp);
		}
		const bin = resolve(values.bin);
		const serverSpec = JSON.stringify({
			bin: seedBin,
			work,
			sizes: seeded,
			seeds: Math.max(0, ...swarm.map((spec) => spec.seeds)),
			startupMs: timeoutMs,
		});
		const command = [
			process.execPath,
			SELF,
			"--role",
			"servers",
			"--spec",
			serverSpec,
		];
		if (values.link) {
			command.unshift("ip", "netns", "exec", "bench");
		}
		const servers = spawn(command[0], command.slice(1), {
			stdio: ["pipe", "pipe", "inherit"],
			detached: true,
		});
		// Listened for from the start: an exit that came earlier would never be seen again
		const exited = new Promise((done) => {
			servers.once("exit", done);
			servers.once("error", done);
		});
		servers.stdin.on("error", () => {});
		stopServers = async () => {
			servers.stdin.end();
			const timer = setTimeout(() => killTree(servers), 15_000);
			await exited;
			clearTimeout(timer);
		};
		const overdue = setTimeout(
			() => killTree(servers),
			timeoutMs + STARTUP_GRACE_MS,
		);
		try {
			await new Promise((done, fail) => {
				servers.stdout.once("data", done);
				exited.then(() => fail(new Error("the servers did not start")));
			});
		} finally {
			clearTimeout(overdue);
		}

		const bench = {
			bin,
			work,
			host,
			out: join(work, "out"),
			hashes: {},
			timeoutMs,
		};
		for (const spec of specs) {
			for (const tool of values.tool) {
				const samples = [];
				let error = null;
				for (let i = 0; i < Number(values.runs) && !error; i++) {
					for (const dir of ["out", "home", "cli-home"]) {
						rmSync(join(work, dir), { recursive: true, force: true });
					}
					mkdirSync(bench.out, { recursive: true });
					try {
						const sample = await runCase(bench, tool, spec);
						if (!sample) {
							break;
						}
						if (!(await verify(bench, spec))) {
							throw new Error("the downloaded bytes differ");
						}
						samples.push(sample);
					} catch (cause) {
						error = cause.message;
					}
				}
				if (!samples.length && !error) {
					continue;
				}
				const of = (key) =>
					samples
						.map((sample) => sample[key])
						.filter((value) => value !== undefined);
				const secs = of("secs");
				const row = {
					label: values.label,
					link: values.link ?? "loopback",
					utp: values.utp,
					case: spec.name,
					tool,
					runs: samples.length,
					median: secs.length ? median(secs) : null,
					min: secs.length ? Math.min(...secs) : null,
					max: secs.length ? Math.max(...secs) : null,
					cpu: of("cpu").length ? median(of("cpu")) : null,
					rss: of("rss").length ? Math.max(...of("rss")) : null,
					rssSampled: of("rssSampled").length
						? Math.max(...of("rssSampled"))
						: null,
					error,
				};
				rows.push(row);
				console.log(JSON.stringify(row));
			}
		}
	} finally {
		await stopServers();
		removeLink();
		rmSync(join(work, "out"), { recursive: true, force: true });
		removeWork();
	}
	if (values.json) {
		writeFileSync(values.json, `${JSON.stringify(rows, null, "\t")}\n`);
	}
}

if (process.argv[1] && resolve(process.argv[1]) === SELF) {
	await main();
}
