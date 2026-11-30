import type { SinkConfig, UploadSinkRecord } from "../types/upload.ts";

export interface SavedLogin {
	id: string;
	label: string;
	protocol: string;
	account: string;
}

interface FileLink {
	scheme: "ftp" | "ftps" | "sftp";
	host: string;
	port: number;
	namesLogin: boolean;
}

const DEFAULT_PORTS = { ftp: 21, ftps: 990, sftp: 22 } as const;

const bareHost = (host: string) =>
	host
		.trim()
		.replace(/^\[|\]$/g, "")
		.replace(/\.$/, "")
		.toLowerCase();

const sameHost = (a: string, b: string) =>
	bareHost(a) !== "" && bareHost(a) === bareHost(b);

const USUAL_FTP_PORTS: number[] = [DEFAULT_PORTS.ftp, DEFAULT_PORTS.ftps];

const sameFtpPort = (saved: number, link: number) =>
	saved === link ||
	(USUAL_FTP_PORTS.includes(saved) && USUAL_FTP_PORTS.includes(link));

const parseFileLink = (link: string): FileLink | null => {
	const text = link.trim();
	const scheme = /^(ftps|sftp|ftp):\/\//i.exec(text)?.[1].toLowerCase() as
		| FileLink["scheme"]
		| undefined;
	if (!scheme) {
		return null;
	}
	try {
		const url = new URL(text);
		return {
			scheme,
			host: url.hostname,
			port: url.port ? Number(url.port) : DEFAULT_PORTS[scheme],
			namesLogin: url.username !== "" || url.password !== "",
		};
	} catch {
		return null;
	}
};

// the engine applies the same rule again before it signs in (saved_login.rs)
export const savedLoginFits = (config: SinkConfig, link: string): boolean => {
	const parsed = parseFileLink(link);
	if (!parsed || parsed.namesLogin) {
		return false;
	}
	if (config.kind === "sftp") {
		return (
			parsed.scheme === "sftp" &&
			!!config.username &&
			sameHost(config.host, parsed.host) &&
			(config.port || DEFAULT_PORTS.sftp) === parsed.port
		);
	}
	if (config.kind === "ftp") {
		return (
			parsed.scheme !== "sftp" &&
			!!config.username &&
			sameHost(config.host, parsed.host) &&
			sameFtpPort(config.port || DEFAULT_PORTS.ftp, parsed.port) &&
			(!config.secure || parsed.scheme === "ftps")
		);
	}
	return false;
};

const describe = (sink: UploadSinkRecord): SavedLogin | null => {
	const config = sink.config;
	if ((config.kind !== "sftp" && config.kind !== "ftp") || !config.username) {
		return null;
	}
	const usual = config.kind === "sftp" ? DEFAULT_PORTS.sftp : DEFAULT_PORTS.ftp;
	const port = config.port && config.port !== usual ? `:${config.port}` : "";
	return {
		id: sink.id,
		label: sink.label || config.host,
		protocol: config.kind === "ftp" && config.secure ? "ftps" : config.kind,
		account: `${config.username}@${config.host}${port}`,
	};
};

export const savedLogins = (sinks: UploadSinkRecord[]): SavedLogin[] =>
	sinks.flatMap((sink) => describe(sink) ?? []);

export const savedLoginsFor = (
	sinks: UploadSinkRecord[],
	links: string[],
): SavedLogin[] =>
	savedLogins(
		sinks.filter((sink) =>
			links.some((link) => savedLoginFits(sink.config, link)),
		),
	);

export const sameLoginServer = (saved: SinkConfig, typed: SinkConfig) => {
	if (saved.kind === "sftp" && typed.kind === "sftp") {
		return (
			sameHost(saved.host, typed.host) &&
			(saved.port || DEFAULT_PORTS.sftp) ===
				(typed.port || DEFAULT_PORTS.sftp) &&
			(!typed.username || typed.username === saved.username)
		);
	}
	if (saved.kind === "ftp" && typed.kind === "ftp") {
		return (
			sameHost(saved.host, typed.host) &&
			sameFtpPort(
				saved.port || DEFAULT_PORTS.ftp,
				typed.port || DEFAULT_PORTS.ftp,
			) &&
			(!saved.secure || !!typed.secure) &&
			(!typed.username || typed.username === saved.username)
		);
	}
	return false;
};
