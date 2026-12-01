import assert from "node:assert/strict";
import { test } from "node:test";
import { isCurlCommand, joinCurlLines, parseCurlCommand } from "./curl.ts";

test("a Chrome bash command keeps the URL byte for byte and reads its headers", () => {
	const url =
		"https://cdn.example.com/f.zip?X-Amz-Signature=abc%2B%2F&x=1+2&x=3&flag&empty=#part";
	const parsed = parseCurlCommand(
		`curl '${url}' -H 'accept: */*' -H 'referer: https://example.com/page' -H 'user-agent: Mozilla/5.0 (X11)' -b 'sid=abc; cf_clearance=xyz' --compressed`,
	);
	assert.deepEqual(parsed, {
		uri: url,
		headers: {
			cookie: "sid=abc; cf_clearance=xyz",
			referer: "https://example.com/page",
			userAgent: "Mozilla/5.0 (X11)",
		},
	});
});

test("header names are matched without regard to case", () => {
	const parsed = parseCurlCommand(
		"curl 'https://example.com/f.iso' -H 'User-Agent: Firefox/1' -H 'Cookie: a=b' -H 'cookie: c=d' -H 'Referer: https://r.example/' -H 'Authorization: Bearer tok'",
	);
	assert.deepEqual(parsed?.headers, {
		cookie: "a=b; c=d",
		referer: "https://r.example/",
		userAgent: "Firefox/1",
		authorization: "Bearer tok",
	});
});

test("dedicated options are read and the output name becomes the file name", () => {
	const parsed = parseCurlCommand(
		"curl -sSL -o out.bin -A 'UA/1.0' -e 'https://ref.example/;auto' --cookie 'k=v' 'https://example.com/dl?id=5&x=y'",
	);
	assert.deepEqual(parsed, {
		uri: "https://example.com/dl?id=5&x=y",
		out: "out.bin",
		headers: {
			cookie: "k=v",
			userAgent: "UA/1.0",
			referer: "https://ref.example/",
		},
	});
});

test("an output path, a cookie file and stdout are not taken over", () => {
	const parsed = parseCurlCommand(
		"curl -o /tmp/x.bin -b cookies.txt https://example.com/a",
	);
	assert.deepEqual(parsed, { uri: "https://example.com/a", headers: {} });
	assert.equal(
		parseCurlCommand("curl -o - https://example.com/a")?.out,
		undefined,
	);
});

test("values of other options are never mistaken for the address", () => {
	const parsed = parseCurlCommand(
		"curl -x http://proxy.example:8080 --referer https://ref.example/ -d 'https://callback.example/' --connect-timeout 5 -X POST https://example.com/real.bin",
	);
	assert.equal(parsed?.uri, "https://example.com/real.bin");
	assert.equal(parsed?.headers.referer, "https://ref.example/");
	assert.equal(
		parseCurlCommand("curl --url https://example.com/u.bin -H 'X-A: 1'")?.uri,
		"https://example.com/u.bin",
	);
});

test("an attached short option value and a flag cluster are understood", () => {
	const parsed = parseCurlCommand(
		"curl -Lo name.zip -AUA/2 https://example.com/z",
	);
	assert.deepEqual(parsed, {
		uri: "https://example.com/z",
		out: "name.zip",
		headers: { userAgent: "UA/2" },
	});
});

test("a Windows cmd command is read after its lines are joined", () => {
	const text = [
		'curl ^"https://example.com/file.zip?a=1^&b=2^" ^',
		'  -H ^"accept: */*^" ^',
		'  -H ^"cookie: sid=abc; q=^%^22x^%^22; quoted=^\\^"y^\\^"^" ^',
		'  -H ^"user-agent: Mozilla/5.0 (Windows NT 10.0; Win64; x64)^"',
	].join("\r\n");
	const joined = joinCurlLines(text);
	assert.equal(joined.includes("\n"), false);
	assert.deepEqual(parseCurlCommand(joined), {
		uri: "https://example.com/file.zip?a=1&b=2",
		headers: {
			cookie: 'sid=abc; q=%22x%22; quoted="y"',
			userAgent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64)",
		},
	});
});

test("text without a cmd-style curl command is left alone by the line joiner", () => {
	const links = "https://example.com/a^\nhttps://example.com/b";
	assert.equal(joinCurlLines(links), links);
	const bash = "curl 'https://example.com/a' \\\n  -H 'a: b'";
	assert.equal(joinCurlLines(bash), bash);
});

test("ANSI-C quoting and backslash escapes are decoded", () => {
	const parsed = parseCurlCommand(
		"curl $'https://example.com/it\\'s%20here.bin' -H $'cookie: a=\\x41\\u00e9\\tb' -H user-agent:\\ Plain",
	);
	assert.deepEqual(parsed, {
		uri: "https://example.com/it's%20here.bin",
		headers: { cookie: "a=Aé\tb", userAgent: "Plain" },
	});
});

test("credentials become a Basic header for web links only", () => {
	assert.equal(
		parseCurlCommand("curl -u user:pässword https://example.com/a")?.headers
			.authorization,
		`Basic ${Buffer.from("user:pässword", "utf8").toString("base64")}`,
	);
	assert.equal(
		parseCurlCommand(
			"curl -u user:pw -H 'Authorization: Bearer t' https://example.com/a",
		)?.headers.authorization,
		"Bearer t",
	);
	assert.equal(
		parseCurlCommand("curl --oauth2-bearer tok https://example.com/a")?.headers
			.authorization,
		"Bearer tok",
	);
	assert.deepEqual(
		parseCurlCommand("curl -u anonymous:pw ftp://example.com/pub/f.bin"),
		{ uri: "ftp://example.com/pub/f.bin", headers: {} },
	);
});

test("a bare host gets curl's default scheme", () => {
	assert.equal(
		parseCurlCommand("curl example.com/file.bin")?.uri,
		"http://example.com/file.bin",
	);
});

test("lines that are not a usable curl command give null", () => {
	for (const line of [
		"",
		"curl",
		"curl ",
		"curling.example/file",
		"https://example.com/curl thing",
		"curl -G -d q=1",
		"curl 'https://example.com/unterminated",
		'curl "https://example.com/unterminated',
		"curl file:///etc/passwd",
		"curl 'javascript:alert(1)'",
		"curl 'http://'",
	]) {
		assert.equal(parseCurlCommand(line), null, line);
	}
});

test("curl commands are recognised by their first word", () => {
	assert.equal(isCurlCommand("  curl https://example.com"), true);
	assert.equal(isCurlCommand("CURL.EXE https://example.com"), true);
	assert.equal(isCurlCommand("curl"), false);
	assert.equal(isCurlCommand("curlhttps://example.com"), false);
	assert.equal(isCurlCommand("magnet:?xt=urn:btih:curl "), false);
});
