import assert from "node:assert/strict";
import { test } from "node:test";
import {
	median,
	parseCase,
	parseRange,
	parseUsage,
	smallBody,
	trackerReply,
} from "./bench-downloads.mjs";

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
	for (const text of ["ftp:1", "http:big", "bt:1:0", "cli:hot"]) {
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
