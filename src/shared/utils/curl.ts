export interface CurlHeaders {
	cookie?: string;
	referer?: string;
	userAgent?: string;
	authorization?: string;
}

export interface ParsedCurlCommand {
	uri: string;
	out?: string;
	headers: CurlHeaders;
}

const VALUE_SHORT_OPTIONS = "AbcCdDeEFHKmoPQrtTuUwxXyYz";

const VALUE_LONG_OPTIONS = new Set([
	"abstract-unix-socket",
	"aws-sigv4",
	"cacert",
	"capath",
	"cert",
	"cert-type",
	"ciphers",
	"config",
	"connect-timeout",
	"connect-to",
	"continue-at",
	"cookie",
	"cookie-jar",
	"data",
	"data-ascii",
	"data-binary",
	"data-raw",
	"data-urlencode",
	"dns-servers",
	"doh-url",
	"dump-header",
	"form",
	"form-string",
	"ftp-port",
	"header",
	"interface",
	"json",
	"key",
	"key-type",
	"limit-rate",
	"local-port",
	"max-filesize",
	"max-redirs",
	"max-time",
	"noproxy",
	"oauth2-bearer",
	"output",
	"output-dir",
	"pass",
	"pinnedpubkey",
	"preproxy",
	"proto",
	"proto-default",
	"proto-redir",
	"proxy",
	"proxy-header",
	"proxy-user",
	"quote",
	"range",
	"referer",
	"request",
	"resolve",
	"retry",
	"retry-delay",
	"retry-max-time",
	"socks4",
	"socks4a",
	"socks5",
	"socks5-hostname",
	"speed-limit",
	"speed-time",
	"time-cond",
	"tls-max",
	"unix-socket",
	"upload-file",
	"url",
	"user",
	"user-agent",
	"write-out",
]);

const SHORT_TO_LONG: Record<string, string> = {
	A: "user-agent",
	b: "cookie",
	e: "referer",
	H: "header",
	o: "output",
	u: "user",
};

const ANSI_C_ESCAPES: Record<string, string> = {
	n: "\n",
	r: "\r",
	t: "\t",
	a: "\x07",
	b: "\b",
	f: "\f",
	v: "\v",
	e: "\x1b",
};

export const isCurlCommand = (line = ""): boolean =>
	/^curl(\.exe)?\s/i.test(line.trimStart());

const isCmdFormat = (text: string): boolean => text.includes('^"');

export const joinCurlLines = (text = ""): string => {
	if (!/^\s*curl(\.exe)?\s/im.test(text) || !isCmdFormat(text)) {
		return text;
	}
	return text.replace(/\^\r?\n/g, " ");
};

const readAnsiC = (input: string, start: number): [string, number] => {
	let out = "";
	let i = start;
	while (i < input.length && input[i] !== "'") {
		if (input[i] !== "\\" || i + 1 >= input.length) {
			out += input[i];
			i += 1;
			continue;
		}
		const next = input[i + 1];
		const hex =
			next === "x"
				? /^[0-9a-fA-F]{1,2}/.exec(input.slice(i + 2))
				: next === "u"
					? /^[0-9a-fA-F]{1,4}/.exec(input.slice(i + 2))
					: null;
		if (hex) {
			out += String.fromCodePoint(Number.parseInt(hex[0], 16));
			i += 2 + hex[0].length;
			continue;
		}
		out += ANSI_C_ESCAPES[next] ?? next;
		i += 2;
	}
	return [out, i + 1];
};

const tokenize = (command: string): string[] | null => {
	const input = isCmdFormat(command)
		? command.replace(/\^([\s\S])/g, "$1")
		: command;
	const tokens: string[] = [];
	let current = "";
	let open = false;
	let i = 0;
	while (i < input.length) {
		const ch = input[i];
		if (/\s/.test(ch)) {
			if (open) {
				tokens.push(current);
				current = "";
				open = false;
			}
			i += 1;
		} else if (ch === "'") {
			const end = input.indexOf("'", i + 1);
			if (end < 0) {
				return null;
			}
			current += input.slice(i + 1, end);
			open = true;
			i = end + 1;
		} else if (ch === "$" && input[i + 1] === "'") {
			const [text, next] = readAnsiC(input, i + 2);
			if (next > input.length) {
				return null;
			}
			current += text;
			open = true;
			i = next;
		} else if (ch === '"') {
			i += 1;
			let closed = false;
			while (i < input.length) {
				if (input[i] === '"') {
					closed = true;
					i += 1;
					break;
				}
				if (input[i] === "\\" && '"\\$`'.includes(input[i + 1] ?? "")) {
					current += input[i + 1];
					i += 2;
				} else {
					current += input[i];
					i += 1;
				}
			}
			if (!closed) {
				return null;
			}
			open = true;
		} else if (ch === "\\" && i + 1 < input.length) {
			current += input[i + 1];
			open = true;
			i += 2;
		} else {
			current += ch;
			open = true;
			i += 1;
		}
	}
	if (open) {
		tokens.push(current);
	}
	return tokens;
};

const collectOptions = (
	tokens: string[],
): { positional: string[]; options: Map<string, string[]> } => {
	const positional: string[] = [];
	const options = new Map<string, string[]>();
	const add = (name: string, value: string) => {
		options.set(name, [...(options.get(name) ?? []), value]);
	};
	for (let i = 0; i < tokens.length; i += 1) {
		const token = tokens[i];
		if (token.startsWith("--") && token.length > 2) {
			const eq = token.indexOf("=");
			const name = eq > 0 ? token.slice(2, eq) : token.slice(2);
			if (!VALUE_LONG_OPTIONS.has(name)) {
				continue;
			}
			if (eq > 0) {
				add(name, token.slice(eq + 1));
			} else if (i + 1 < tokens.length) {
				i += 1;
				add(name, tokens[i]);
			}
		} else if (token.startsWith("-") && token.length > 1 && token !== "--") {
			for (let j = 1; j < token.length; j += 1) {
				const flag = token[j];
				if (!VALUE_SHORT_OPTIONS.includes(flag)) {
					continue;
				}
				const attached = token.slice(j + 1);
				let value = attached;
				if (!attached && i + 1 < tokens.length) {
					i += 1;
					value = tokens[i];
				}
				add(SHORT_TO_LONG[flag] ?? flag, value);
				break;
			}
		} else {
			positional.push(token);
		}
	}
	return { positional, options };
};

const basicAuthorization = (credentials: string): string => {
	const bytes = new TextEncoder().encode(credentials);
	let binary = "";
	for (const byte of bytes) {
		binary += String.fromCharCode(byte);
	}
	return `Basic ${btoa(binary)}`;
};

const resolveUri = (
	positional: string[],
	explicit: string | undefined,
): string => {
	const candidate =
		explicit ??
		positional.find((value) => /^[a-z][a-z0-9+.-]*:\/\//i.test(value)) ??
		positional[0] ??
		"";
	const uri = /^[a-z][a-z0-9+.-]*:\/\//i.test(candidate)
		? candidate
		: candidate
			? `http://${candidate}`
			: "";
	if (!/^(https?|ftps?|sftp):\/\//i.test(uri)) {
		return "";
	}
	try {
		new URL(uri);
	} catch {
		return "";
	}
	return uri;
};

export const parseCurlCommand = (line = ""): ParsedCurlCommand | null => {
	if (!isCurlCommand(line)) {
		return null;
	}
	const tokens = tokenize(line.trim());
	if (!tokens || tokens.length < 2) {
		return null;
	}
	const { positional, options } = collectOptions(tokens.slice(1));
	const uri = resolveUri(positional, options.get("url")?.[0]);
	if (!uri) {
		return null;
	}

	const headers: CurlHeaders = {};
	const cookies: string[] = [];
	for (const header of options.get("header") ?? []) {
		const colon = header.indexOf(":");
		if (colon <= 0) {
			continue;
		}
		const name = header.slice(0, colon).trim().toLowerCase();
		const value = header.slice(colon + 1).trim();
		if (!value) {
			continue;
		}
		if (name === "cookie") {
			cookies.push(value);
		} else if (name === "referer") {
			headers.referer = value;
		} else if (name === "user-agent") {
			headers.userAgent = value;
		} else if (name === "authorization") {
			headers.authorization = value;
		}
	}
	for (const cookie of options.get("cookie") ?? []) {
		if (cookie.includes("=")) {
			cookies.push(cookie.trim());
		}
	}
	if (cookies.length > 0) {
		headers.cookie = cookies.join("; ");
	}
	const userAgent = options.get("user-agent")?.at(-1);
	if (userAgent) {
		headers.userAgent = userAgent;
	}
	const referer = options
		.get("referer")
		?.at(-1)
		?.replace(/;auto$/, "");
	if (referer) {
		headers.referer = referer;
	}
	if (!headers.authorization) {
		const bearer = options.get("oauth2-bearer")?.at(-1);
		const user = options.get("user")?.at(-1);
		if (bearer) {
			headers.authorization = `Bearer ${bearer}`;
		} else if (user && /^https?:/i.test(uri)) {
			headers.authorization = basicAuthorization(user);
		}
	}

	const output = options.get("output")?.at(-1);
	const out =
		output && !/[\\/]/.test(output) && output !== "-" ? output : undefined;
	return { uri, ...(out ? { out } : {}), headers };
};
